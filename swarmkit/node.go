package main

import (
	"context"
	"crypto/x509"
	"encoding/json"
	"encoding/pem"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"

	"github.com/docker/docker/api/types/container"
	"github.com/docker/docker/api/types/filters"
	docker "github.com/docker/docker/api/types/swarm"
	"github.com/docker/docker/client"
	"github.com/docker/docker/daemon/cluster/convert"
	lncluster "github.com/docker/docker/libnetwork/cluster"
	"github.com/docker/docker/libnetwork/cnmallocator"
	"github.com/moby/swarmkit/swarmd/dockerexec"
	"github.com/moby/swarmkit/v2/agent"
	"github.com/moby/swarmkit/v2/api"
	"github.com/moby/swarmkit/v2/ca"
	"github.com/moby/swarmkit/v2/manager/allocator/networkallocator"
	"github.com/moby/swarmkit/v2/manager/encryption"
	"github.com/moby/swarmkit/v2/node"
	"google.golang.org/grpc"
)

// Credentials live in SwarmKit's encrypted manager state and node certificate files.
// Bootstrap tokens and unlock keys are used only in memory.
type settings struct {
	Listen, Advertise, DataAddr string
	Recover                     bool
	Joining                     string
	NodeID                      string
	Pool                        []string
	Subnet, Port                uint32
	Availability                api.NodeSpec_Availability
}
type peer struct {
	paths
	mu         sync.Mutex
	cfg        *settings
	n          *node.Node
	engine     *exec.Cmd
	engineDone chan error
	overlay    *overlay
	locked     bool
	failure    string
	stop       context.CancelFunc
}

func readJSON(r io.Reader, out any) error { return json.NewDecoder(r).Decode(out) }
func writeJSON(w io.Writer, v any) error  { return json.NewEncoder(w).Encode(v) }
func (p *peer) save(cfg *settings) error {
	if err := os.MkdirAll(p.data, 0700); err != nil {
		return err
	}
	f, err := os.CreateTemp(p.data, ".node-")
	if err != nil {
		return err
	}
	defer os.Remove(f.Name())
	if err = writeJSON(f, cfg); err == nil {
		err = f.Sync()
	}
	closeErr := f.Close()
	if err != nil {
		return err
	}
	if closeErr != nil {
		return closeErr
	}
	return os.Rename(f.Name(), p.settings())
}
func (p *peer) restore() error {
	data, err := os.ReadFile(p.settings())
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		return err
	}
	var cfg settings
	if err = json.Unmarshal(data, &cfg); err != nil {
		return err
	}
	p.cfg = &cfg
	if cfg.Joining != "" && p.missingIdentity() {
		return errors.New("join was interrupted before this node received a certificate; retry swarm join with a valid token")
	}
	return p.resume(nil)
}
func (p *peer) missingIdentity() bool {
	_, err := os.Stat(filepath.Join(p.data, "state", "certificates", "swarm-node.crt"))
	return os.IsNotExist(err)
}

// The signed role survives process failures and manager locking.
func (p *peer) confirmedWorker() bool {
	if p.locked || p.n != nil && p.n.Manager() != nil {
		return false
	}
	data, err := os.ReadFile(filepath.Join(p.data, "state", "certificates", "swarm-node.crt"))
	if err != nil {
		return false
	}
	block, _ := pem.Decode(data)
	if block == nil {
		return false
	}
	cert, err := x509.ParseCertificate(block.Bytes)
	return err == nil && len(cert.Subject.OrganizationalUnit) == 1 && cert.Subject.OrganizationalUnit[0] == ca.WorkerRole
}

func address(raw, defaultPort string, advertise bool) (string, error) {
	if raw == "" {
		raw = "0.0.0.0"
	}
	host, port, err := net.SplitHostPort(raw)
	if err != nil {
		host, port = raw, defaultPort
	}
	n, err := strconv.Atoi(port)
	if err != nil || n < 1 || n > 65535 {
		return "", fmt.Errorf("invalid Swarm port %q", port)
	}
	ip := net.ParseIP(host)
	if ip == nil {
		iface, err := net.InterfaceByName(host)
		if err != nil {
			return "", fmt.Errorf("unknown address or interface %q", host)
		}
		addrs, err := iface.Addrs()
		if err != nil {
			return "", err
		}
		for _, addr := range addrs {
			ipnet, ok := addr.(*net.IPNet)
			if ok && !ipnet.IP.IsLinkLocalUnicast() {
				ip = ipnet.IP
				break
			}
		}
		if ip == nil {
			return "", fmt.Errorf("interface %s has no usable address", host)
		}
	}
	if advertise && ip.IsUnspecified() {
		conn, err := net.Dial("udp", "192.0.2.1:9")
		if err != nil {
			return "", errors.New("specify --advertise-addr for this node")
		}
		ip = conn.LocalAddr().(*net.UDPAddr).IP
		conn.Close()
	}
	return net.JoinHostPort(ip.String(), port), nil
}
func makeSettings(req docker.InitRequest) (*settings, error) {
	listen, err := address(req.ListenAddr, "2377", false)
	if err != nil {
		return nil, err
	}
	host, port, _ := net.SplitHostPort(listen)
	addr := req.AdvertiseAddr
	if addr == "" {
		addr = host
	}
	adv, err := address(addr, port, true)
	if err != nil {
		return nil, err
	}
	availability := api.NodeAvailabilityActive
	switch req.Availability {
	case "", "active":
	case "pause":
		availability = api.NodeAvailabilityPause
	case "drain":
		availability = api.NodeAvailabilityDrain
	default:
		return nil, fmt.Errorf("invalid availability %q", req.Availability)
	}
	if req.DataPathPort != 0 && (req.DataPathPort < 1024 || req.DataPathPort > 49151) {
		return nil, errors.New("data path port must be between 1024 and 49151")
	}
	if req.SubnetSize > 32 {
		return nil, errors.New("subnet mask length must not exceed 32")
	}
	for _, cidr := range req.DefaultAddrPool {
		_, network, err := net.ParseCIDR(cidr)
		if err != nil {
			return nil, err
		}
		bits, total := network.Mask.Size()
		if total != 32 || req.SubnetSize != 0 && bits > int(req.SubnetSize) {
			return nil, fmt.Errorf("invalid default address pool %s", cidr)
		}
	}
	dataAddr := ""
	if req.DataPathAddr != "" {
		v, err := address(req.DataPathAddr, port, true)
		if err != nil {
			return nil, err
		}
		dataAddr, _, _ = net.SplitHostPort(v)
	}
	return &settings{Listen: listen, Advertise: adv, DataAddr: dataAddr, Availability: availability, Pool: req.DefaultAddrPool, Subnet: req.SubnetSize, Port: req.DataPathPort}, nil
}
func (p *peer) startEngine() error {
	if p.engine != nil {
		select {
		case <-p.engineDone:
			p.engine = nil
		default:
			return nil
		}
	}
	socket := filepath.Join(p.run, "executor.sock")
	cmd := exec.Command(p.podbag, "system", "service", "--socket", socket, "--timeout", "0")
	cmd.Env = append(os.Environ(), "PODBAG_SWARM_EXECUTOR_ONLY=1")
	cmd.Stdout, cmd.Stderr = os.Stderr, os.Stderr
	cmd.SysProcAttr = &syscall.SysProcAttr{Pdeathsig: syscall.SIGTERM}
	// Linux sends Pdeathsig when the *creating thread* exits. Keep that
	// thread alive until the executor terminates, even during netns changes.
	started := make(chan error, 1)
	done := make(chan error, 1)
	go func() {
		runtime.LockOSThread()
		defer runtime.UnlockOSThread()
		err := cmd.Start()
		started <- err
		if err == nil {
			done <- cmd.Wait()
		}
	}()
	if err := <-started; err != nil {
		return err
	}
	p.engine, p.engineDone = cmd, done
	for i := 0; i < 150; i++ {
		if ping(socket) {
			return nil
		}
		select {
		case err := <-done:
			p.engine = nil
			return fmt.Errorf("Podbag engine stopped: %v", err)
		case <-time.After(40 * time.Millisecond):
		}
	}
	return errors.New("Podbag executor socket did not open")
}
func (p *peer) start(join, token string, key []byte, lock, force bool) error {
	if err := p.startEngine(); err != nil {
		return err
	}
	cfg := p.cfg
	engine, err := client.NewClientWithOpts(client.WithHost("unix://"+filepath.Join(p.run, "executor.sock")), client.WithVersion("1.43"))
	if err != nil {
		return err
	}
	if p.overlay != nil {
		p.overlay.close()
		p.overlay = nil
	}
	o := &overlay{dependencies: agent.NewDependencyManager(nil), engine: engine, settings: cfg, paths: p.paths, tasks: make(map[string]*api.Task), events: make(chan lncluster.ConfigEventType, 8)}
	o.Executor = dockerexec.NewExecutor(&engineClient{APIClient: engine, overlay: o}, nil)
	n, err := node.New(&node.Config{StateDir: filepath.Join(p.data, "state"), ListenControlAPI: filepath.Join(p.run, "control.sock"),
		ListenRemoteAPI: cfg.Listen, AdvertiseRemoteAPI: cfg.Advertise, JoinAddr: join, JoinToken: token,
		NetworkProvider: cnmallocator.NewProvider(nil), NetworkConfig: &networkallocator.Config{DefaultAddrPool: cfg.Pool, SubnetSize: cfg.Subnet, VXLANUDPPort: cfg.Port},
		Executor: o, Availability: cfg.Availability, AutoLockManagers: lock,
		ForceNewCluster: force, UnlockKey: key, HeartbeatTick: 1, ElectionTick: 10})
	if err != nil {
		return err
	}
	o.node = n
	p.overlay = o
	if err = n.Start(context.Background()); err != nil {
		return err
	}
	p.n = n
	done := make(chan error, 1)
	go func() { done <- n.Err(context.Background()) }()
	observeExit := func(err error) {
		p.mu.Lock()
		defer p.mu.Unlock()
		if p.n == n {
			p.nodeExited(err)
		}
	}
	select {
	case <-n.Ready():
		go func() { observeExit(<-done) }()
		return p.nodeReady(n)
	case err := <-done:
		return p.nodeExited(err)
	case <-time.After(25 * time.Second):
		go func() {
			select {
			case <-n.Ready():
				p.mu.Lock()
				if p.n == n {
					if err := p.nodeReady(n); err != nil {
						p.failure = err.Error()
					}
				}
				p.mu.Unlock()
				observeExit(<-done)
			case err := <-done:
				observeExit(err)
			}
		}()
		return errors.New("the Swarm node is still attempting to connect")
	}
}

func (p *peer) nodeReady(n *node.Node) error {
	p.locked, p.failure = false, ""
	cfg := *p.cfg
	if !cfg.Recover && cfg.Joining == "" && cfg.NodeID == n.NodeID() {
		return nil
	}
	cfg.NodeID, cfg.Recover, cfg.Joining = n.NodeID(), false, ""
	if err := p.save(&cfg); err != nil {
		return err
	}
	*p.cfg = cfg
	return nil
}

func (p *peer) nodeExited(err error) error {
	if err == nil {
		err = errors.New("the Swarm node stopped")
	}
	var bad ca.ErrInvalidKEK
	p.locked = errors.Is(err, node.ErrInvalidUnlockKey) || errors.As(err, &bad)
	p.failure, p.n = err.Error(), nil
	return err
}

func (p *peer) stopNode(ctx context.Context) error {
	if p.n != nil {
		if err := p.n.Stop(ctx); err != nil {
			return err
		}
		p.n = nil
	}
	return nil
}

func (p *peer) removeTasks(ctx context.Context, nodeID string) error {
	if nodeID == "" {
		return nil
	}
	engine, err := client.NewClientWithOpts(client.WithHost("unix://"+filepath.Join(p.run, "executor.sock")), client.WithVersion("1.43"))
	if err != nil {
		return err
	}
	defer engine.Close()
	const label = "com.docker.swarm.node.id"
	tasks, err := engine.ContainerList(ctx, container.ListOptions{All: true, Filters: filters.NewArgs(filters.Arg("label", label+"="+nodeID))})
	if err != nil {
		return err
	}
	for _, task := range tasks {
		if task.Labels[label] != nodeID || task.Labels["com.docker.swarm.task.id"] == "" {
			continue
		}
		if err := engine.ContainerRemove(ctx, task.ID, container.RemoveOptions{Force: true}); err != nil && !client.IsErrNotFound(err) {
			return err
		}
	}
	return nil
}
func (p *peer) shutdown(ctx context.Context) error {
	if err := p.stopNode(ctx); err != nil {
		return err
	}
	if p.overlay != nil {
		p.overlay.close()
		p.overlay = nil
	}
	if p.engine != nil {
		_ = p.engine.Process.Signal(syscall.SIGTERM)
		select {
		case <-p.engineDone:
		case <-ctx.Done():
			return ctx.Err()
		}
		p.engine = nil
	}
	return nil
}
func (p *peer) init(req docker.InitRequest, join, token string) (string, error) {
	legacy := filepath.Join(filepath.Dir(p.data), "swarm")
	if err := os.MkdirAll(legacy, 0700); err != nil {
		return "", err
	}
	l, err := os.OpenFile(filepath.Join(legacy, "lock"), os.O_CREATE|os.O_WRONLY, 0600)
	if err != nil {
		return "", err
	}
	defer l.Close()
	if err = syscall.Flock(int(l.Fd()), syscall.LOCK_EX); err != nil {
		return "", err
	}
	for _, name := range []string{"cluster.json", "membership.json"} {
		if _, err := os.Stat(filepath.Join(legacy, name)); err == nil {
			return "", errors.New("this node is already part of a swarm")
		} else if !os.IsNotExist(err) {
			return "", err
		}
	}
	cfg, err := makeSettings(req)
	if err != nil {
		return "", err
	}
	spec, err := convert.SwarmSpecToGRPC(req.Spec)
	if err != nil {
		return "", err
	}
	if p.cfg != nil && p.cfg.Joining != "" && p.n == nil && join != "" && p.missingIdentity() {
		// Only an unfinished join without an issued node identity can be retried.
		if err = os.RemoveAll(filepath.Join(p.data, "state")); err != nil {
			return "", err
		}
		p.cfg = nil
	}
	cfg.Joining = join
	var unlockKey []byte
	if p.cfg != nil {
		if !req.ForceNewCluster {
			return "", errors.New("this node is already part of a swarm")
		}
		if p.n == nil || p.n.Manager() == nil {
			return "", errors.New("force-new-cluster requires an unlocked manager")
		}
		ctx, c := context.WithTimeout(context.Background(), 30*time.Second)
		defer c()
		// Read the live manager's key before stopping it. If quorum is lost,
		// the operator can supply the saved key after recovery starts.
		keyCtx, cancelKey := context.WithTimeout(ctx, 2*time.Second)
		if conn, err := p.manager(keyCtx); err == nil {
			if res, err := api.NewCAClient(conn).GetUnlockKey(keyCtx, &api.GetUnlockKeyRequest{}); err == nil {
				unlockKey = res.UnlockKey
			}
		}
		cancelKey()
		cfg.Recover = true
		if err = p.shutdown(ctx); err != nil {
			return "", err
		}
	}
	if err = p.save(cfg); err != nil {
		return "", err
	}
	p.cfg = cfg
	if err = p.start(join, token, unlockKey, req.AutoLockManagers, req.ForceNewCluster); err != nil {
		p.failure = err.Error()
		// A failed bootstrap without a node identity may be retried with a different token.
		if !req.ForceNewCluster && p.n == nil && !p.locked {
			if _, staterr := os.Stat(filepath.Join(p.data, "state", "certificates", "swarm-node.crt")); os.IsNotExist(staterr) {
				if cleanup := os.RemoveAll(p.data); cleanup != nil {
					return "", cleanup
				}
				p.cfg = nil
			}
		}
		return "", err
	}
	if join == "" {
		ctx, c := context.WithTimeout(context.Background(), 15*time.Second)
		defer c()
		conn, err := p.manager(ctx)
		if err != nil {
			return "", err
		}
		current, err := cluster(ctx, conn)
		if err != nil {
			return "", err
		}
		merged, err := convert.MergeSwarmSpecToGRPC(req.Spec, current.Spec)
		if err != nil {
			return "", err
		}
		merged.EncryptionConfig.AutoLockManagers = req.AutoLockManagers
		// External CA endpoints, when present, also belong in the initial cluster spec.
		if len(spec.CAConfig.ExternalCAs) > 0 {
			merged.CAConfig.ExternalCAs = spec.CAConfig.ExternalCAs
		}
		_, err = api.NewControlClient(conn).UpdateCluster(ctx, &api.UpdateClusterRequest{ClusterID: current.ID, ClusterVersion: &current.Meta.Version, Spec: &merged})
		if err != nil {
			return "", err
		}
	}
	return p.n.NodeID(), nil
}
func (p *peer) unlock(key string) error {
	if p.cfg == nil || !p.locked {
		return errors.New("this node is not a locked manager")
	}
	b, err := encryption.ParseHumanReadableKey(strings.TrimSpace(key))
	if err != nil {
		return err
	}
	return p.resume(b)
}
func (p *peer) resume(key []byte) error {
	return p.start("", "", key, false, p.cfg.Recover)
}

func (p *peer) manager(ctx context.Context) (*grpc.ClientConn, error) {
	if p.n == nil || p.n.Manager() == nil {
		return nil, errors.New("this node is not an active swarm manager")
	}
	ch := p.n.ListenControlSocket(ctx)
	for {
		select {
		case conn, ok := <-ch:
			if !ok {
				return nil, errors.New("manager connection closed")
			}
			if conn != nil {
				return conn, nil
			}
		case <-ctx.Done():
			return nil, ctx.Err()
		}
	}
}
func cluster(ctx context.Context, conn *grpc.ClientConn) (*api.Cluster, error) {
	out, err := api.NewControlClient(conn).ListClusters(ctx, &api.ListClustersRequest{})
	if err != nil {
		return nil, err
	}
	if len(out.Clusters) != 1 {
		return nil, errors.New("manager has no cluster state")
	}
	return out.Clusters[0], nil
}
