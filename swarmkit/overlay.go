package main

import (
	"context"
	"errors"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/docker/docker/api/types/container"
	"github.com/docker/docker/api/types/filters"

	"github.com/docker/docker/client"
	"github.com/docker/docker/libnetwork"
	lncluster "github.com/docker/docker/libnetwork/cluster"
	"github.com/docker/docker/libnetwork/config"
	"github.com/docker/docker/libnetwork/netlabel"
	"github.com/docker/docker/libnetwork/options"
	nt "github.com/docker/docker/libnetwork/types"
	"github.com/moby/swarmkit/v2/agent/exec"
	"github.com/moby/swarmkit/v2/api"
	"github.com/moby/swarmkit/v2/node"
)

// Libnetwork asks its cluster provider for gossip peers and for the VTEP
// address. SwarmKit supplies the keys and the endpoint addresses over mTLS.
type overlay struct {
	exec.Executor
	dependencies exec.DependencyManager
	engine       client.APIClient
	settings     *settings
	paths        paths
	node         *node.Node
	manager      atomic.Bool
	mu           sync.Mutex
	keys         []*nt.EncryptionKey
	controller   *libnetwork.Controller
	ingress      *api.NetworkAttachment
	attachments  map[string]net.IP
	tasks        map[string]*api.Task
	leases       map[string]*attachmentTask
	leaseChanged chan struct{}
	events       chan lncluster.ConfigEventType
}

func hostOf(address string) string { host, _, _ := net.SplitHostPort(address); return host }
func (o *overlay) IsManager() bool { return o.manager.Load() }
func (o *overlay) IsAgent() bool   { return true }

// Libnetwork uses this local address for the IPsec policy source. Gossip
// binds to Listen and continues to advertise the control-plane address.
func (o *overlay) GetLocalAddress() string {
	if o.settings.DataAddr != "" {
		return o.settings.DataAddr
	}
	return hostOf(o.settings.Advertise)
}
func (o *overlay) GetListenAddress() string    { return o.settings.Listen }
func (o *overlay) GetAdvertiseAddress() string { return hostOf(o.settings.Advertise) }
func (o *overlay) GetDataPathAddress() string  { return o.settings.DataAddr }
func (o *overlay) GetRemoteAddressList() []string {
	var addrs []string
	if o.node != nil {
		for _, r := range o.node.Remotes() {
			addrs = append(addrs, r.Addr)
		}
	}
	return addrs
}
func (o *overlay) ListenClusterEvents() <-chan lncluster.ConfigEventType { return o.events }

func (o *overlay) Secrets() exec.SecretsManager { return o.dependencies.Secrets() }
func (o *overlay) Configs() exec.ConfigsManager { return o.dependencies.Configs() }
func (o *overlay) Controller(t *api.Task) (exec.Controller, error) {
	if t.Spec.GetAttachment() != nil {
		return &attachmentTask{o: o, task: t.Copy(), stopped: make(chan struct{})}, nil
	}
	spec := t.Spec.GetContainer()
	if len(t.Networks) > 0 || spec != nil && len(spec.Secrets)+len(spec.Configs) > 0 {
		o.mu.Lock()
		o.tasks[t.ID] = t.Copy()
		o.mu.Unlock()
	}
	return o.Executor.Controller(t)
}
func (o *overlay) Configure(ctx context.Context, n *api.Node) error {
	// Node.Stop holds the SwarmKit node lock while it waits for this executor.
	// Network cleanup may ask libnetwork for the local role on that same call.
	o.manager.Store(n.Role == api.NodeRoleManager)
	o.mu.Lock()
	defer o.mu.Unlock()
	old := o.attachments
	o.attachments = map[string]net.IP{}
	o.ingress = nil
	for _, a := range append(append([]*api.NetworkAttachment(nil), n.Attachments...), n.Attachment) {
		if a == nil || a.Network == nil || len(a.Addresses) == 0 {
			continue
		}
		ip, _, _ := net.ParseCIDR(a.Addresses[0])
		o.attachments[a.Network.ID] = ip
		if a.Network.Spec.Ingress {
			o.ingress = a
		}
	}
	if o.controller != nil {
		for id := range old {
			if _, present := o.attachments[id]; !present {
				if nw, err := o.controller.NetworkByID(id); err == nil {
					if err = nw.Delete(libnetwork.NetworkDeleteOptionRemoveLB); err != nil {
						return err
					}
				}
			}
		}
	}
	if err := o.ensureIngress(); err != nil {
		return err
	}
	return o.Executor.Configure(ctx, n)
}
func (o *overlay) SetNetworkBootstrapKeys(keys []*api.EncryptionKey) error {
	o.mu.Lock()
	defer o.mu.Unlock()
	o.keys = nil
	for _, k := range keys {
		o.keys = append(o.keys, &nt.EncryptionKey{Subsystem: k.Subsystem, Algorithm: int32(k.Algorithm), Key: append([]byte(nil), k.Key...), LamportTime: k.LamportTime})
	}
	if o.controller != nil {
		return o.controller.SetKeys(o.keys)
	}
	return o.ensureIngress()
}

// A rootful node joins ingress even if the scheduler assigns its tasks elsewhere.
func (o *overlay) ensureIngress() error {
	if os.Geteuid() != 0 || len(o.keys) == 0 || o.ingress == nil {
		return nil
	}
	if err := o.start(); err != nil {
		return err
	}
	_, err := o.network(o.ingress)
	return err
}

// Start a store-local controller when SwarmKit assigns an overlay to this node.
func (o *overlay) start() error {
	if o.controller != nil {
		return nil
	}
	if os.Geteuid() != 0 {
		return errors.New("Swarm overlay endpoints require rootful Linux networking")
	}
	if len(o.keys) == 0 {
		return errors.New("the manager has not delivered overlay network keys")
	}
	active := map[string]interface{}{}
	tasks, err := o.engine.ContainerList(context.Background(), container.ListOptions{All: true, Filters: filters.NewArgs(filters.Arg("label", sandboxIDLabel))})
	if err != nil {
		return err
	}
	for _, task := range tasks {
		if id := task.Labels[sandboxIDLabel]; id != "" && task.Labels[taskLabel] != "" {
			active[id] = []libnetwork.SandboxOption{}
		}
	}
	containers, err := os.ReadDir(o.paths.attachmentsDir(""))
	if err != nil && !os.IsNotExist(err) {
		return err
	}
	for _, container := range containers {
		records, err := o.paths.localAttachments(container.Name())
		if err != nil {
			return err
		}
		for _, r := range records {
			active[r.Sandbox] = []libnetwork.SandboxOption{}
		}
	}
	c, err := libnetwork.New(config.OptionDriverConfig("bridge", options.Generic{netlabel.GenericData: options.Generic{"EnableIPTables": true, "EnableIPForwarding": true}}), config.OptionActiveSandboxes(active), config.OptionDataDir(filepath.Join(o.paths.data, "libnetwork")), config.OptionExecRoot(filepath.Join(o.paths.run, "libnetwork")))
	if err != nil {
		return err
	}
	if err = c.SetKeys(o.keys); err != nil {
		c.Stop()
		return err
	}
	o.controller = c
	o.events = make(chan lncluster.ConfigEventType, 2)
	c.SetClusterProvider(o)
	o.events <- lncluster.EventNetworkKeysAvailable
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	if err := c.WaitForNetworkAgent(ctx); err != nil {
		o.stopController()
		return err
	}
	return nil
}

// Leave releases task and load-balancer namespaces belonging to this controller.
func (o *overlay) removeNetworks(ctx context.Context) error {
	o.mu.Lock()
	defer o.mu.Unlock()
	if o.controller == nil {
		return nil
	}
	for id := range o.tasks {
		if sb, err := o.controller.GetSandbox(id); err == nil {
			if err := sb.Delete(); err != nil {
				return err
			}
		}
	}
	for _, network := range o.controller.Networks(ctx) {
		if network.Dynamic() && network.Type() == "overlay" {
			if err := network.Delete(libnetwork.NetworkDeleteOptionRemoveLB); err != nil {
				return err
			}
		}
	}
	return nil
}

func (o *overlay) close() {
	o.mu.Lock()
	defer o.mu.Unlock()
	o.stopController()
	_ = o.engine.Close()
}
func (o *overlay) stopController() {
	if o.controller != nil {
		o.events <- lncluster.EventNodeLeave
		o.controller.WaitForNetworkAgentExit()
		o.controller.Stop()
		o.controller = nil
	}
}
func (o *overlay) network(a *api.NetworkAttachment) (*libnetwork.Network, error) {
	n := a.Network
	if existing, err := o.controller.NetworkByID(n.ID); err == nil {
		return existing, nil
	}
	if n.DriverState == nil || n.DriverState.Name != "overlay" || n.IPAM == nil {
		return nil, fmt.Errorf("unsupported network on task: %s", n.ID)
	}
	opts := []libnetwork.NetworkOption{libnetwork.NetworkOptionDynamic(), libnetwork.NetworkOptionPersist(false), libnetwork.NetworkOptionDriverOpts(n.DriverState.Options), libnetwork.NetworkOptionIngress(n.Spec.Ingress), libnetwork.NetworkOptionAttachable(n.Spec.Attachable), libnetwork.NetworkOptionScope("swarm")}
	if n.Spec.Internal {
		opts = append(opts, libnetwork.NetworkOptionInternalNetwork())
	}
	if ip := o.attachments[n.ID]; ip != nil {
		opts = append(opts, libnetwork.NetworkOptionLBEndpoint(ip))
	}
	var v4, v6 []*libnetwork.IpamConf
	for _, ic := range n.IPAM.Configs {
		cfg := &libnetwork.IpamConf{PreferredPool: ic.Subnet, SubPool: ic.Range, Gateway: ic.Gateway}
		if strings.Contains(ic.Subnet, ":") {
			v6 = append(v6, cfg)
		} else {
			v4 = append(v4, cfg)
		}
	}
	driver := "default"
	if n.IPAM.Driver != nil && n.IPAM.Driver.Name != "" {
		driver = n.IPAM.Driver.Name
	}
	opts = append(opts, libnetwork.NetworkOptionIpam(driver, "", v4, v6, nil))
	return o.controller.NewNetwork("overlay", n.Spec.Annotations.Name, n.ID, opts...)
}
func (o *overlay) sandbox(t *api.Task) (*libnetwork.Sandbox, error) {
	sb, lookupErr := o.controller.GetSandbox(t.ID)
	opts := []libnetwork.SandboxOption{libnetwork.OptionHostname(t.Annotations.Name)}
	if spec := t.Spec.GetContainer(); spec != nil && spec.DNSConfig != nil {
		dns := spec.DNSConfig
		opts = append(opts, libnetwork.OptionDNS(dns.Nameservers), libnetwork.OptionDNSSearch(dns.Search), libnetwork.OptionDNSOptions(dns.Options))
	}
	if lookupErr != nil {
		var err error
		sb, err = o.controller.NewSandbox(t.ID, opts...)
		if err != nil {
			return nil, err
		}
	}
	connected := map[string]bool{}
	for _, ep := range sb.Endpoints() {
		connected[ep.ID()] = true
	}
	complete := false
	defer func() {
		if !complete && lookupErr != nil {
			_ = sb.Delete()
		}
	}()
	for _, a := range t.Networks {
		nw, err := o.network(a)
		if err != nil {
			return nil, err
		}
		name := fmt.Sprintf("%s.%d.%s", t.ServiceAnnotations.Name, t.Slot, t.ID)
		if ep, err := nw.EndpointByName(name); err == nil && connected[ep.ID()] {
			continue
		}
		var ip4, ip6, vip net.IP
		for _, addr := range a.Addresses {
			ip, _, err := net.ParseCIDR(addr)
			if err != nil {
				return nil, err
			}
			if ip.To4() != nil {
				ip4 = ip
			} else {
				ip6 = ip
			}
		}
		var ports []*libnetwork.PortConfig
		if t.Endpoint != nil {
			for _, v := range t.Endpoint.VirtualIPs {
				if v.NetworkID == a.Network.ID {
					vip, _, _ = net.ParseCIDR(v.Addr)
				}
			}
			if a.Network.Spec.Ingress {
				for _, p := range t.Endpoint.Ports {
					if p.PublishMode == api.PublishModeIngress {
						ports = append(ports, &libnetwork.PortConfig{Name: p.Name, Protocol: libnetwork.PortConfig_Protocol(p.Protocol), TargetPort: p.TargetPort, PublishedPort: p.PublishedPort})
					}
				}
			}
		}
		ep, err := nw.CreateEndpoint(name, libnetwork.CreateOptionIpam(ip4, ip6, nil, nil), libnetwork.CreateOptionDNSNames([]string{name}), libnetwork.CreateOptionService(t.ServiceAnnotations.Name, t.ServiceID, vip, ports, a.Aliases))
		if err != nil {
			return nil, err
		}
		if err = ep.Join(sb); err != nil {
			_ = ep.Delete(true)
			return nil, err
		}
	}
	if err := sb.EnableService(); err != nil {
		return nil, err
	}
	complete = true
	return sb, nil
}
