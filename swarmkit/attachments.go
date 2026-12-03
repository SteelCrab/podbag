package main

import (
	"context"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/docker/docker/api/types"
	"github.com/docker/docker/api/types/network"
	"github.com/docker/docker/libnetwork"
	"github.com/moby/swarmkit/v2/api"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

// The manager allocates an attachable network address in an attachment task.
// A local container can keep this allocation across process restarts.
type attachmentRecord struct {
	Container, ContainerName, Task, Network, Name, Endpoint, Sandbox string
	Addresses, Aliases                                               []string
	Primary                                                          bool `json:",omitempty"`
}
type attachmentRequest struct {
	Network, Name      string
	Addresses, Aliases []string
	Existing           bool
}
type attachmentTask struct {
	o       *overlay
	task    *api.Task
	stopped chan struct{}
	once    sync.Once
}

func (a *attachmentTask) Update(context.Context, *api.Task) error { return nil }
func (a *attachmentTask) Prepare(context.Context) error           { return nil }
func (a *attachmentTask) Start(context.Context) error {
	a.o.mu.Lock()
	defer a.o.mu.Unlock()
	a.o.tasks[a.task.ID] = a.task.Copy()
	if a.o.leases == nil {
		a.o.leases = map[string]*attachmentTask{}
	}
	a.o.leases[a.task.ID] = a
	a.o.notifyLease()
	return nil
}
func (a *attachmentTask) Wait(ctx context.Context) error {
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-a.stopped:
		return nil
	}
}
func (a *attachmentTask) Shutdown(context.Context) error      { return a.Close() }
func (a *attachmentTask) Terminate(ctx context.Context) error { return a.Shutdown(ctx) }
func (a *attachmentTask) Remove(context.Context) error {
	a.o.mu.Lock()
	defer a.o.mu.Unlock()
	delete(a.o.tasks, a.task.ID)
	delete(a.o.leases, a.task.ID)
	a.o.notifyLease()
	return nil
}
func (a *attachmentTask) Close() error { a.once.Do(func() { close(a.stopped) }); return nil }

func (p paths) attachmentsDir(id string) string { return filepath.Join(p.data, "attachments", id) }
func (p paths) localAttachments(id string) ([]attachmentRecord, error) {
	files, err := os.ReadDir(p.attachmentsDir(id))
	if err != nil && !os.IsNotExist(err) {
		return nil, err
	}
	records := []attachmentRecord{}
	for _, f := range files {
		if !strings.HasSuffix(f.Name(), ".json") {
			continue
		}
		data, err := os.ReadFile(filepath.Join(p.attachmentsDir(id), f.Name()))
		if err != nil {
			return nil, err
		}
		var r attachmentRecord
		if err = json.Unmarshal(data, &r); err != nil {
			return nil, err
		}
		records = append(records, r)
	}
	return records, nil
}
func (p *peer) attachment(ctx context.Context, r *http.Request, id string) (any, int, error) {
	if _, err := hex.DecodeString(id); err != nil || len(id) != 64 {
		return nil, 400, errors.New("expected a full container ID")
	}
	records, err := p.localAttachments(id)
	if err != nil {
		return nil, 500, err
	}
	if r.Method == "GET" {
		return records, 200, nil
	}
	if p.n == nil || p.n.Agent() == nil {
		return nil, 503, errors.New("Swarm agent is unavailable")
	}
	var in attachmentRequest
	if err = decode(r, &in); err != nil {
		return nil, 400, err
	}
	if r.Method == "PUT" {
		if len(records) == 0 {
			return nil, 200, nil
		}
		if p.overlay == nil {
			return nil, 503, errors.New("overlay controller is unavailable")
		}
		o := p.overlay
		o.mu.Lock()
		defer o.mu.Unlock()
		if err := o.start(); err != nil {
			return nil, 500, err
		}
		sb, err := o.controller.GetSandbox(id)
		if err != nil {
			return nil, 500, err
		}
		// The shim publishes this namespace only while its container init is blocked.
		path := filepath.Join(p.run, id+".starting-netns")
		return nil, 200, setContainerNamespace(sb, path)
	}
	if r.Method == "DELETE" {
		found := false
		for _, record := range records {
			if in.Network != "" && in.Network != record.Network && in.Network != record.Name {
				continue
			}
			if in.Network != "" && record.Primary {
				return nil, 409, errors.New("cannot disconnect the container's primary network")
			}
			found = true
			if err = p.detach(ctx, record); err != nil {
				return nil, 500, err
			}
		}
		if !found && in.Network != "" {
			return nil, 404, errors.New("container is not attached to that network")
		}
		return nil, 200, nil
	}
	if r.Method != "POST" || in.Network == "" {
		return nil, 400, errors.New("a network is required")
	}
	for _, record := range records {
		if record.Network == in.Network || record.Name == in.Network {
			return nil, 409, errors.New("container is already attached")
		}
	}
	alloc := p.n.Agent().ResourceAllocator()
	task, err := alloc.AttachNetwork(ctx, id, in.Network, in.Addresses)
	if err != nil {
		return nil, 400, err
	}
	record, err := p.overlay.attach(ctx, id, task, in)
	if err != nil {
		cleanup, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		_ = alloc.DetachNetwork(cleanup, task)
		return nil, 500, err
	}
	return record, 201, nil
}

func (o *overlay) attach(ctx context.Context, id, task string, in attachmentRequest) (attachmentRecord, error) {
	if _, err := o.allocatedTask(ctx, task); err != nil {
		return attachmentRecord{}, err
	}
	o.mu.Lock()
	if o.tasks[task] == nil {
		o.mu.Unlock()
		return attachmentRecord{}, errors.New("network allocation expired")
	}
	defer o.mu.Unlock()
	var zero attachmentRecord
	if err := o.start(); err != nil {
		return zero, err
	}
	a := o.tasks[task].Networks[0]
	nw, err := o.network(a)
	if err != nil {
		return zero, err
	}
	sb, err := o.controller.GetSandbox(id)
	newSandbox := err != nil
	if newSandbox {
		var opts []libnetwork.SandboxOption
		var path string
		if in.Existing {
			ctr, err := o.engine.ContainerInspect(ctx, id)
			if err != nil {
				return zero, err
			}
			if ctr.HostConfig == nil || ctr.HostConfig.NetworkMode.IsHost() {
				return zero, errors.New("cannot attach an endpoint to the host network namespace")
			}
			if ctr.State != nil && ctr.State.Pid > 0 {
				path = fmt.Sprintf("/proc/%d/ns/net", ctr.State.Pid)
				opts = append(opts, libnetwork.OptionUseExternalKey())
			}
		}
		sb, err = o.controller.NewSandbox(id, opts...)
		if err != nil {
			return zero, err
		}
		if path != "" {
			if err = setContainerNamespace(sb, path); err != nil {
				_ = sb.Delete()
				return zero, err
			}
		}
	}
	done := false
	defer func() {
		if !done && newSandbox {
			_ = sb.Delete()
		}
	}()
	var ip4, ip6 net.IP
	for _, addr := range a.Addresses {
		ip, _, err := net.ParseCIDR(addr)
		if err != nil {
			return zero, err
		}
		if ip.To4() != nil {
			ip4 = ip
		} else {
			ip6 = ip
		}
	}
	names := append([]string{in.Name, id[:12]}, in.Aliases...)
	ep, err := nw.CreateEndpoint(in.Name, libnetwork.CreateOptionIpam(ip4, ip6, nil, nil), libnetwork.CreateOptionDNSNames(names))
	if err != nil {
		return zero, err
	}
	defer func() {
		if !done {
			_ = ep.Delete(true)
		}
	}()
	if err = ep.Join(sb); err != nil {
		return zero, err
	}
	if err = sb.EnableService(); err != nil {
		return zero, err
	}
	record := attachmentRecord{Primary: !in.Existing, Container: id, ContainerName: in.Name, Task: task, Network: nw.ID(), Name: nw.Name(), Endpoint: ep.ID(), Sandbox: sb.ID(), Addresses: a.Addresses, Aliases: in.Aliases}
	dir := o.paths.attachmentsDir(id)
	if err = os.MkdirAll(dir, 0700); err != nil {
		return zero, err
	}
	f, err := os.CreateTemp(dir, ".attachment-")
	if err != nil {
		return zero, err
	}
	defer os.Remove(f.Name())
	err = writeJSON(f, record)
	if closeErr := f.Close(); err == nil {
		err = closeErr
	}
	if err != nil {
		return zero, err
	}
	if err = os.Rename(f.Name(), filepath.Join(dir, task+".json")); err != nil {
		return zero, err
	}
	done = true
	return record, nil
}

func (p *peer) leaveAttachments(ctx context.Context, force bool) error {
	dirs, err := os.ReadDir(p.attachmentsDir(""))
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		return err
	}
	for _, dir := range dirs {
		records, err := p.localAttachments(dir.Name())
		if err != nil {
			return err
		}
		for _, r := range records {
			if !force {
				if p.n == nil || p.n.Agent() == nil {
					return errors.New("cannot release network attachments until the node rejoins the swarm")
				}
				if err := p.detach(ctx, r); err != nil {
					return err
				}
				continue
			}
			if p.n != nil && p.n.Agent() != nil {
				// The manager may be unavailable during a forced leave.
				attempt, cancel := context.WithTimeout(ctx, time.Second)
				_ = p.n.Agent().ResourceAllocator().DetachNetwork(attempt, r.Task)
				cancel()
			}
			if err = p.releaseAttachment(r); err != nil {
				return err
			}
		}
	}
	return nil
}

func (p *peer) detach(ctx context.Context, r attachmentRecord) error {
	if err := p.n.Agent().ResourceAllocator().DetachNetwork(ctx, r.Task); err != nil && status.Code(err) != codes.NotFound {
		return err
	}
	return p.releaseAttachment(r)
}

func (p *peer) releaseAttachment(r attachmentRecord) error {
	o := p.overlay
	if o == nil {
		return nil
	}
	o.mu.Lock()
	defer o.mu.Unlock()
	if o.controller != nil {
		if nw, err := o.controller.NetworkByID(r.Network); err == nil {
			if ep, err := nw.EndpointByID(r.Endpoint); err == nil {
				if err = ep.Delete(true); err != nil {
					return err
				}
			}
		}
		if sb, err := o.controller.GetSandbox(r.Container); err == nil && len(sb.Endpoints()) == 0 {
			if err = sb.Delete(); err != nil {
				return err
			}
		}
	}
	dir := p.attachmentsDir(r.Container)
	if err := os.Remove(filepath.Join(dir, r.Task+".json")); err != nil && !os.IsNotExist(err) {
		return err
	}
	if entries, err := os.ReadDir(dir); err == nil && len(entries) == 0 {
		return os.Remove(dir)
	}
	return nil
}

func (p paths) networkContainers(network *types.NetworkResource) error {
	dirs, err := os.ReadDir(p.attachmentsDir(""))
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		return err
	}
	network.Containers = map[string]types.EndpointResource{}
	for _, dir := range dirs {
		records, err := p.localAttachments(dir.Name())
		if err != nil {
			return err
		}
		for _, r := range records {
			if r.Network != network.ID {
				continue
			}
			v := types.EndpointResource{Name: r.ContainerName, EndpointID: r.Endpoint}
			for _, address := range r.Addresses {
				if strings.Contains(address, ":") {
					v.IPv6Address = address
				} else {
					v.IPv4Address = address
				}
			}
			network.Containers[r.Container] = v
		}
	}
	return nil
}

// notifyLease wakes waiters on both assignment and removal. Call with mu held.
func (o *overlay) notifyLease() {
	if o.leaseChanged != nil {
		close(o.leaseChanged)
	}
	o.leaseChanged = make(chan struct{})
}
func (o *overlay) allocatedTask(ctx context.Context, id string) (*api.Task, error) {
	for {
		o.mu.Lock()
		if t := o.tasks[id]; t != nil && len(t.Networks) == 1 {
			o.mu.Unlock()
			return t, nil
		}
		if o.leaseChanged == nil {
			o.leaseChanged = make(chan struct{})
		}
		changed := o.leaseChanged
		o.mu.Unlock()
		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-changed:
		}
	}
}

func (o *overlay) lease(target, container string) *attachmentTask {
	o.mu.Lock()
	defer o.mu.Unlock()
	for _, l := range o.leases {
		if l.task.Spec.GetAttachment().ContainerID != container {
			continue
		}
		for _, a := range l.task.Networks {
			if a.Network.ID == target || a.Network.Spec.Annotations.Name == target {
				return l
			}
		}
	}
	return nil
}

func (o *overlay) AttachNetwork(target, container string, addresses []string) (*network.NetworkingConfig, error) {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	agent := o.node.Agent()
	if agent == nil {
		return nil, errors.New("Swarm agent is unavailable")
	}
	task, err := agent.ResourceAllocator().AttachNetwork(ctx, container, target, addresses)
	if err != nil {
		return nil, err
	}
	t, err := o.allocatedTask(ctx, task)
	if err != nil {
		cleanup, stop := context.WithTimeout(context.Background(), 5*time.Second)
		defer stop()
		_ = agent.ResourceAllocator().DetachNetwork(cleanup, task)
		return nil, err
	}
	a := t.Networks[0]
	ep := &network.EndpointSettings{NetworkID: a.Network.ID, IPAMConfig: &network.EndpointIPAMConfig{}, Aliases: a.Aliases}
	for _, addr := range a.Addresses {
		ip, _, err := net.ParseCIDR(addr)
		if err != nil {
			return nil, err
		}
		if ip.To4() != nil {
			ep.IPAMConfig.IPv4Address = ip.String()
		} else {
			ep.IPAMConfig.IPv6Address = ip.String()
		}
	}
	return &network.NetworkingConfig{EndpointsConfig: map[string]*network.EndpointSettings{a.Network.Spec.Annotations.Name: ep}}, nil
}
func (o *overlay) DetachNetwork(target, container string) error {
	l := o.lease(target, container)
	if l == nil {
		return status.Error(codes.NotFound, "network attachment not found")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	agent := o.node.Agent()
	if agent == nil {
		return errors.New("Swarm agent is unavailable")
	}
	if err := agent.ResourceAllocator().DetachNetwork(ctx, l.task.ID); err != nil && status.Code(err) != codes.NotFound {
		return err
	}
	return l.Close()
}
func (o *overlay) UpdateAttachment(target, container string, cfg *network.NetworkingConfig) error {
	l := o.lease(target, container)
	if l == nil || cfg == nil {
		return errors.New("network attachment is unavailable")
	}
	// The agent has already supplied the authoritative IP allocation in this task.
	for _, ep := range cfg.EndpointsConfig {
		if ep != nil && ep.NetworkID == l.task.Networks[0].Network.ID {
			return nil
		}
	}
	return errors.New("network attachment configuration does not match the assigned network")
}
func (o *overlay) WaitForDetachment(ctx context.Context, name, networkID, task, container string) error {
	l := o.lease(networkID, container)
	if l == nil || l.task.ID != task {
		return nil
	}
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-l.stopped:
		return nil
	}
}

// Keep the namespace open during the bind mount, even if the process exits.
func setContainerNamespace(sb *libnetwork.Sandbox, path string) error {
	ns, err := os.Open(path)
	if err != nil {
		return err
	}
	defer ns.Close()
	current, err := ns.Stat()
	if err != nil {
		return err
	}
	host, err := os.Stat("/proc/self/ns/net")
	if err != nil {
		return err
	}
	if os.SameFile(host, current) {
		return errors.New("cannot attach an endpoint to the host network namespace")
	}
	if old, err := os.Stat(sb.Key()); err == nil && os.SameFile(old, current) {
		return nil
	}
	return sb.SetKey(fmt.Sprintf("/proc/self/fd/%d", ns.Fd()))
}
