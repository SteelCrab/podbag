package main

import (
	"context"
	"os"
	"path/filepath"
	"strings"

	"github.com/docker/docker/api/types"
	"github.com/docker/docker/api/types/container"
	"github.com/docker/docker/api/types/events"
	"github.com/docker/docker/api/types/network"
	"github.com/docker/docker/client"
	ocispec "github.com/opencontainers/image-spec/specs-go/v1"
)

// Interpose only the networking of SwarmKit-assigned overlay tasks. The
// container, image, mounts, lifecycle and logs still use the Podbag engine.
type engineClient struct {
	client.APIClient
	overlay *overlay
}

const sandboxLabel = "io.podbag.swarm.netns"
const sandboxIDLabel = "io.podbag.swarm.sandbox-id"
const taskDirLabel = "io.podbag.swarm.task-files"
const taskLabel = "com.docker.swarm.task.id"

func (e *engineClient) NetworkCreate(ctx context.Context, name string, opts types.NetworkCreate) (types.NetworkCreateResponse, error) {
	if opts.Driver == "overlay" {
		return types.NetworkCreateResponse{}, nil
	}
	return e.APIClient.NetworkCreate(ctx, name, opts)
}

func (e *engineClient) ContainerCreate(ctx context.Context, c *container.Config, h *container.HostConfig, netcfg *network.NetworkingConfig, platform *ocispec.Platform, name string) (container.CreateResponse, error) {
	delete(c.Labels, sandboxLabel)
	delete(c.Labels, sandboxIDLabel)
	delete(c.Labels, taskDirLabel)
	o := e.overlay
	o.mu.Lock()
	t := o.tasks[c.Labels[taskLabel]]
	if t == nil {
		o.mu.Unlock()
		return e.APIClient.ContainerCreate(ctx, c, h, netcfg, platform, name)
	}
	defer o.mu.Unlock()
	dir, mounts, err := o.taskFiles(ctx, t)
	if err != nil {
		return container.CreateResponse{}, err
	}
	if dir != "" {
		c.Labels[taskDirLabel] = filepath.Base(dir)
		h.Mounts = append(h.Mounts, mounts...)
	}
	success := false
	defer func() {
		if dir != "" && !success {
			_ = os.RemoveAll(dir)
		}
	}()
	if len(t.Networks) == 0 {
		result, err := e.APIClient.ContainerCreate(ctx, c, h, netcfg, platform, name)
		success = err == nil
		return result, err
	}
	if err := o.start(); err != nil {
		return container.CreateResponse{}, err
	}
	existing, _ := o.controller.GetSandbox(t.ID)
	sb, err := o.sandbox(t)
	if err != nil {
		return container.CreateResponse{}, err
	}
	c.Labels[sandboxLabel] = filepath.Base(sb.Key())
	c.Labels[sandboxIDLabel] = sb.ID()
	h.NetworkMode = "none"
	h.DNS = []string{"127.0.0.11"}
	result, err := e.APIClient.ContainerCreate(ctx, c, h, nil, platform, name)
	if err != nil && existing == nil {
		_ = sb.Delete()
	}
	success = err == nil
	return result, err
}
func (e *engineClient) ContainerRemove(ctx context.Context, id string, opts container.RemoveOptions) error {
	ctr, err := e.APIClient.ContainerInspect(ctx, id)
	if err != nil {
		return err
	}
	if err = e.APIClient.ContainerRemove(ctx, id, opts); err != nil {
		return err
	}
	o := e.overlay
	o.mu.Lock()
	defer o.mu.Unlock()
	if ctr.Config == nil {
		return nil
	}
	taskID := ctr.Config.Labels[taskLabel]
	delete(o.tasks, taskID)
	if dir := ctr.Config.Labels[taskDirLabel]; strings.HasPrefix(dir, "task-") && filepath.Base(dir) == dir {
		root, err := o.paths.taskFilesRoot()
		if err != nil {
			return err
		}
		if strings.HasPrefix(dir, "task-exec-") {
			root = filepath.Join(o.paths.run, "executable-task-files")
		}
		if err = os.RemoveAll(filepath.Join(root, dir)); err != nil {
			return err
		}
	}
	if o.controller != nil && ctr.Config.Labels[sandboxLabel] != "" {
		if sb, err := o.controller.GetSandbox(taskID); err == nil {
			return sb.Delete()
		}
	}
	return nil
}

// An overlay can be shared by many running tasks. The manager owns its
// lifetime. Never translate a task's removal into deletion of a local bridge.
func (e *engineClient) NetworkRemove(context.Context, string) error {
	return nil
}

// The Podbag and Docker Engine events APIs filter container names under
// "container". SwarmKit's standalone executor calls that filter "name".
func (e *engineClient) Events(ctx context.Context, opts types.EventsOptions) (<-chan events.Message, <-chan error) {
	names := opts.Filters.Get("name")
	for _, name := range names {
		opts.Filters.Del("name", name)
		opts.Filters.Add("container", name)
	}
	stream, errs := e.APIClient.Events(ctx, opts)
	// The Engine stream starts at subscription. A short task may already have
	// finished between SwarmKit's first inspect and registration of this stream.
	if len(names) != 1 {
		return stream, errs
	}
	ctr, err := e.ContainerInspect(ctx, names[0])
	if err != nil || ctr.State == nil {
		return stream, errs
	}
	var action events.Action
	switch {
	case ctr.State.Status == "exited" || ctr.State.Status == "dead":
		action = events.ActionDie
	case ctr.State.Health != nil && ctr.State.Health.Status == types.Healthy:
		action = events.ActionHealthStatusHealthy
	case ctr.State.Health != nil && ctr.State.Health.Status == types.Unhealthy:
		action = events.ActionHealthStatusUnhealthy
	default:
		return stream, errs
	}
	out := make(chan events.Message, 1)
	out <- events.Message{Type: events.ContainerEventType, Action: action, Actor: events.Actor{ID: ctr.ID, Attributes: map[string]string{"name": names[0]}}}
	go func() {
		defer close(out)
		for {
			select {
			case <-ctx.Done():
				return
			case msg, ok := <-stream:
				if !ok {
					return
				}
				select {
				case out <- msg:
				case <-ctx.Done():
					return
				}
			}
		}
	}()
	return out, errs
}
