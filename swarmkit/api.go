package main

import (
	"context"
	"errors"
	"fmt"
	"net"
	"net/http"
	"os"
	"strconv"
	"strings"

	"time"

	"github.com/docker/docker/api/types/filters"
	docker "github.com/docker/docker/api/types/swarm"
	"github.com/docker/docker/daemon/cluster/convert"
	"github.com/moby/swarmkit/v2/api"
	"github.com/moby/swarmkit/v2/manager/encryption"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

func (p *peer) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	path := versionless(r.URL.Path)
	w.Header().Set("Api-Version", "1.44")
	if path == "/_ping" {
		fmt.Fprint(w, "OK")
		return
	}
	if path == "/version" {
		w.Header().Set("Content-Type", "application/json")
		_ = writeJSON(w, map[string]string{"ApiVersion": "1.44", "MinAPIVersion": "1.24"})
		return
	}
	parts := strings.Split(strings.Trim(path, "/"), "/")
	if r.Method == "GET" && len(parts) == 3 && parts[2] == "logs" && (parts[0] == "tasks" || parts[0] == "services") {
		p.logs(w, r, parts[0], parts[1])
		return
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	ctx, cancel := context.WithTimeout(r.Context(), 45*time.Second)
	defer cancel()
	result, code, err := p.request(ctx, r, path)
	if err != nil {
		switch status.Code(err) {
		case codes.InvalidArgument:
			code = 400
		case codes.NotFound:
			code = 404
		case codes.AlreadyExists, codes.Aborted:
			code = 409
		case codes.PermissionDenied:
			code = 403
		}
		if code < 400 {
			code = 500
		}
		fail(w, code, err)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(code)
	if result != nil {
		_ = writeJSON(w, result)
	}
}
func (p *peer) request(ctx context.Context, r *http.Request, path string) (any, int, error) {
	if id, ok := strings.CutPrefix(path, "/podbag/attachments/"); ok {
		return p.attachment(ctx, r, id)
	}
	switch r.Method + " " + path {
	case "GET /info":
		return map[string]any{"Swarm": p.info(ctx)}, 200, nil
	case "POST /swarm/init":
		var req docker.InitRequest
		if err := decode(r, &req); err != nil {
			return nil, 400, err
		}
		id, err := p.init(req, "", "")
		return id, 200, err
	case "POST /swarm/join":
		var req docker.JoinRequest
		if err := decode(r, &req); err != nil {
			return nil, 400, err
		}
		if len(req.RemoteAddrs) == 0 || req.JoinToken == "" {
			return nil, 400, errors.New("a manager address and join token are required")
		}
		_, err := p.init(docker.InitRequest{ListenAddr: req.ListenAddr, AdvertiseAddr: req.AdvertiseAddr, DataPathAddr: req.DataPathAddr, Availability: req.Availability}, req.RemoteAddrs[0], req.JoinToken)
		return nil, 200, err
	case "POST /swarm/unlock":
		var req docker.UnlockRequest
		if err := decode(r, &req); err != nil {
			return nil, 400, err
		}
		return nil, 200, p.unlock(req.UnlockKey)
	case "POST /swarm/leave":
		if p.cfg == nil {
			return nil, 503, errors.New("this node is not part of a swarm")
		}
		if (p.locked || p.n != nil && p.n.Manager() != nil) && !param(r, "force") {
			return nil, 503, errors.New("leaving a manager may remove the last copy of cluster state; use --force to confirm")
		}
		id := p.cfg.NodeID
		if p.n != nil {
			id = p.n.NodeID()
		}
		if err := p.leaveAttachments(ctx); err != nil {
			return nil, 500, err
		}
		if err := p.stopNode(ctx); err != nil {
			return nil, 500, err
		}
		if err := p.removeTasks(ctx, id); err != nil {
			return nil, 500, err
		}
		if p.overlay != nil {
			if err := p.overlay.removeNetworks(ctx); err != nil {
				return nil, 500, err
			}
		}
		if err := p.shutdown(ctx); err != nil {
			return nil, 500, err
		}
		if err := p.removeTaskFiles(); err != nil {
			return nil, 500, err
		}
		if err := os.RemoveAll(p.data); err != nil {
			return nil, 500, err
		}
		p.cfg = nil
		p.locked = false
		p.failure = ""
		p.stop()
		return nil, 200, nil
	}
	if r.Method == "GET" && (path == "/networks" || strings.HasPrefix(path, "/networks/")) && p.n != nil && p.n.Manager() == nil {
		f, err := filters.FromJSON(r.URL.Query().Get("filters"))
		if err != nil {
			return nil, 400, err
		}
		return p.networks(ctx, nil, r, strings.Split(strings.Trim(path, "/"), "/"), f)
	}
	if name, ok := strings.CutPrefix(path, "/distribution/"); ok && r.Method == "GET" && p.overlay != nil {
		if ref, ok := strings.CutSuffix(name, "/json"); ok {
			result, err := p.overlay.engine.DistributionInspect(ctx, ref, r.Header.Get("X-Registry-Auth"))
			return result, 200, err
		}
	}
	conn, err := p.manager(ctx)
	if err != nil {
		return nil, 503, err
	}
	c := api.NewControlClient(conn)
	switch r.Method + " " + path {
	case "GET /swarm":
		obj, err := cluster(ctx, conn)
		if err != nil {
			return nil, 500, err
		}
		return convert.SwarmFromGRPC(*obj), 200, nil
	case "GET /swarm/unlockkey":
		obj, err := api.NewCAClient(conn).GetUnlockKey(ctx, &api.GetUnlockKeyRequest{})
		if err != nil {
			return nil, 500, err
		}
		if len(obj.UnlockKey) == 0 {
			return map[string]string{"UnlockKey": ""}, 200, nil
		}
		return map[string]string{"UnlockKey": encryption.HumanReadableKey(obj.UnlockKey)}, 200, nil
	case "POST /swarm/update":
		var spec docker.Spec
		if err := decode(r, &spec); err != nil {
			return nil, 400, err
		}
		current, err := cluster(ctx, conn)
		if err != nil {
			return nil, 500, err
		}
		ver, err := version(r)
		if err != nil {
			return nil, 400, err
		}
		next, err := convert.MergeSwarmSpecToGRPC(spec, current.Spec)
		if err != nil {
			return nil, 400, err
		}
		_, err = c.UpdateCluster(ctx, &api.UpdateClusterRequest{ClusterID: current.ID, ClusterVersion: ver, Spec: &next, Rotation: api.KeyRotation{
			WorkerJoinToken: param(r, "rotateWorkerToken"), ManagerJoinToken: param(r, "rotateManagerToken"), ManagerUnlockKey: param(r, "rotateManagerUnlockKey"),
		}})
		return nil, 200, err
	}
	return p.objects(ctx, r, path, c)
}
func param(r *http.Request, key string) bool {
	v, _ := strconv.ParseBool(r.URL.Query().Get(key))
	return v
}
func version(r *http.Request) (*api.Version, error) {
	v, err := strconv.ParseUint(r.URL.Query().Get("version"), 10, 64)
	if err != nil {
		return nil, errors.New("a valid object version is required")
	}
	return &api.Version{Index: v}, nil
}
func (p *peer) info(ctx context.Context) docker.Info {
	out := docker.Info{LocalNodeState: docker.LocalNodeStateInactive}
	if p.cfg == nil {
		return out
	}
	out.Error = p.failure
	if p.locked {
		out.LocalNodeState = docker.LocalNodeStateLocked
		return out
	}
	if p.n == nil {
		out.LocalNodeState = docker.LocalNodeStateError
		return out
	}
	out.NodeID = p.n.NodeID()
	out.NodeAddr, _, _ = net.SplitHostPort(p.cfg.Advertise)
	out.LocalNodeState = docker.LocalNodeStatePending
	select {
	case <-p.n.Ready():
		out.LocalNodeState = docker.LocalNodeStateActive
	default:
	}
	for _, m := range p.n.Remotes() {
		out.RemoteManagers = append(out.RemoteManagers, docker.Peer{NodeID: m.NodeID, Addr: m.Addr})
	}
	conn, err := p.manager(ctx)
	if err != nil {
		return out
	}
	out.ControlAvailable = true
	return managerInfo(ctx, conn, out)
}
func managerInfo(ctx context.Context, conn *grpc.ClientConn, out docker.Info) docker.Info {
	if c, err := cluster(ctx, conn); err == nil {
		v := convert.SwarmFromGRPC(*c)
		out.Cluster = &v.ClusterInfo
	}
	if nodes, err := api.NewControlClient(conn).ListNodes(ctx, &api.ListNodesRequest{}); err == nil {
		out.Nodes = len(nodes.Nodes)
		for _, n := range nodes.Nodes {
			if n.ManagerStatus != nil {
				out.Managers++
			}
		}
	}
	return out
}
