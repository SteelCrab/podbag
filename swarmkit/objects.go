package main

import (
	"context"
	"errors"
	"net/http"
	"strings"

	"github.com/docker/docker/api/types/filters"
	docker "github.com/docker/docker/api/types/swarm"
	"github.com/docker/docker/daemon/cluster/convert"
	runopts "github.com/docker/docker/runconfig/opts"
	"github.com/moby/swarmkit/v2/api"
	"github.com/moby/swarmkit/v2/api/naming"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

func findService(ctx context.Context, c api.ControlClient, key string) (*api.Service, error) {
	all, err := c.ListServices(ctx, &api.ListServicesRequest{})
	if err != nil {
		return nil, err
	}
	var match *api.Service
	for _, s := range all.Services {
		if s.ID == key {
			return s, nil
		}
	}
	for _, s := range all.Services {
		if s.Spec.Annotations.Name == key {
			return s, nil
		}
	}
	for _, s := range all.Services {
		if strings.HasPrefix(s.ID, key) {
			if match != nil {
				return nil, status.Error(codes.InvalidArgument, "ambiguous service ID")
			}
			match = s
		}
	}
	if match == nil {
		return nil, status.Error(codes.NotFound, "service not found: "+key)
	}
	return match, nil
}
func serviceStatus(ctx context.Context, c api.ControlClient, services ...*docker.Service) error {
	ids := make([]string, 0, len(services))
	for _, s := range services {
		ids = append(ids, s.ID)
	}
	if len(ids) == 0 {
		return nil
	}
	resp, err := c.ListServiceStatuses(ctx, &api.ListServiceStatusesRequest{Services: ids})
	if err != nil {
		return err
	}
	for _, s := range services {
		for _, v := range resp.Statuses {
			if v.ServiceID == s.ID {
				s.ServiceStatus = &docker.ServiceStatus{RunningTasks: v.RunningTasks, DesiredTasks: v.DesiredTasks, CompletedTasks: v.CompletedTasks}
				break
			}
		}
	}
	return nil
}
func (p *peer) objects(ctx context.Context, r *http.Request, path string, c api.ControlClient) (any, int, error) {
	parts := strings.Split(strings.Trim(path, "/"), "/")
	f, err := filters.FromJSON(r.URL.Query().Get("filters"))
	if err != nil {
		return nil, 400, err
	}
	switch parts[0] {
	case "networks":
		return p.networks(ctx, c, r, parts, f)
	case "configs":
		return configs(ctx, c, r, parts, f)
	case "secrets":
		return secrets(ctx, c, r, parts, f)
	case "nodes":
		if len(parts) == 1 && r.Method == "GET" {
			list := &api.ListNodesRequest_Filters{IDPrefixes: f.Get("id"), NamePrefixes: f.Get("name"), Labels: runopts.ConvertKVStringsToMap(f.Get("label")), NodeLabels: runopts.ConvertKVStringsToMap(f.Get("node.label"))}
			list.Roles, err = filterStates[api.NodeRole](f, "role", api.NodeRole_value)
			if err != nil {
				return nil, 400, err
			}
			list.Memberships, err = filterStates[api.NodeSpec_Membership](f, "membership", api.NodeSpec_Membership_value)
			if err != nil {
				return nil, 400, err
			}
			nodes, err := c.ListNodes(ctx, &api.ListNodesRequest{Filters: list})
			if err != nil {
				return nil, 500, err
			}
			result := []docker.Node{}
			for _, n := range nodes.Nodes {
				result = append(result, convert.NodeFromGRPC(*n))
			}
			return result, 200, nil
		}
		if len(parts) < 2 {
			break
		}
		id := parts[1]
		if id == "self" {
			id = p.n.NodeID()
		} else {
			id, err = findNodeID(ctx, c, id)
			if err != nil {
				return nil, 404, err
			}
		}
		if r.Method == "GET" {
			v, err := c.GetNode(ctx, &api.GetNodeRequest{NodeID: id})
			if err != nil {
				return nil, 404, err
			}
			return convert.NodeFromGRPC(*v.Node), 200, nil
		}
		if len(parts) == 3 && parts[2] == "update" && r.Method == "POST" {
			var input docker.NodeSpec
			if err := decode(r, &input); err != nil {
				return nil, 400, err
			}
			ver, err := version(r)
			if err != nil {
				return nil, 400, err
			}
			spec, err := convert.NodeSpecToGRPC(input)
			if err != nil {
				return nil, 400, err
			}
			_, err = c.UpdateNode(ctx, &api.UpdateNodeRequest{NodeID: id, NodeVersion: ver, Spec: &spec})
			return nil, 200, err
		}
		if len(parts) == 2 && r.Method == "DELETE" {
			_, err := c.RemoveNode(ctx, &api.RemoveNodeRequest{NodeID: id, Force: param(r, "force")})
			return nil, 200, err
		}
	case "services":
		if len(parts) == 1 && r.Method == "GET" {
			runtimes := f.Get("runtime")
			if len(runtimes) == 0 {
				runtimes = []string{"container"}
			}
			all, err := c.ListServices(ctx, &api.ListServicesRequest{Filters: &api.ListServicesRequest_Filters{IDPrefixes: f.Get("id"), NamePrefixes: f.Get("name"), Labels: runopts.ConvertKVStringsToMap(f.Get("label")), Runtimes: runtimes}})
			if err != nil {
				return nil, 500, err
			}
			out := []*docker.Service{}
			for _, s := range all.Services {
				v, err := convert.ServiceFromGRPC(*s)
				if err != nil {
					return nil, 500, err
				}
				if f.ExactMatch("mode", serviceMode(v.Spec.Mode)) {
					out = append(out, &v)
				}
			}
			if param(r, "status") {
				err = serviceStatus(ctx, c, out...)
			}
			return out, 200, err
		}
		if len(parts) == 2 && parts[1] == "create" && r.Method == "POST" {
			var input docker.ServiceSpec
			if err := decode(r, &input); err != nil {
				return nil, 400, err
			}
			if err := resolveNetworks(ctx, c, &input); err != nil {
				return nil, 400, err
			}
			spec, err := convert.ServiceSpecToGRPC(input)
			if err != nil {
				return nil, 400, err
			}
			if err := validateTaskResources(&spec.Task); err != nil {
				return nil, 400, err
			}
			if ctr := spec.Task.GetContainer(); ctr != nil && r.Header.Get("X-Registry-Auth") != "" {
				ctr.PullOptions = &api.ContainerSpec_PullOptions{RegistryAuth: r.Header.Get("X-Registry-Auth")}
			}
			out, err := c.CreateService(ctx, &api.CreateServiceRequest{Spec: &spec})
			if err != nil {
				return nil, 400, err
			}
			return map[string]string{"ID": out.Service.ID}, 201, nil
		}
		if len(parts) < 2 {
			break
		}
		s, err := findService(ctx, c, parts[1])
		if err != nil {
			return nil, 404, err
		}
		if len(parts) == 2 && r.Method == "GET" {
			v, err := convert.ServiceFromGRPC(*s)
			if err != nil {
				return nil, 500, err
			}
			if err = serviceStatus(ctx, c, &v); err != nil {
				return nil, 500, err
			}
			return v, 200, nil
		}
		if len(parts) == 2 && r.Method == "DELETE" {
			_, err = c.RemoveService(ctx, &api.RemoveServiceRequest{ServiceID: s.ID})
			return nil, 200, err
		}
		if len(parts) == 3 && parts[2] == "update" && r.Method == "POST" {
			var input docker.ServiceSpec
			if err := decode(r, &input); err != nil {
				return nil, 400, err
			}
			if err := resolveNetworks(ctx, c, &input); err != nil {
				return nil, 400, err
			}
			spec, err := convert.ServiceSpecToGRPC(input)
			if err != nil {
				return nil, 400, err
			}
			if err := validateTaskResources(&spec.Task); err != nil {
				return nil, 400, err
			}
			ver, err := version(r)
			if err != nil {
				return nil, 400, err
			}
			if ctr := spec.Task.GetContainer(); ctr != nil {
				if auth := r.Header.Get("X-Registry-Auth"); auth != "" {
					ctr.PullOptions = &api.ContainerSpec_PullOptions{RegistryAuth: auth}
				} else {
					source := &s.Spec
					switch r.URL.Query().Get("registryAuthFrom") {
					case "", "spec":
					case "previous-spec":
						source = s.PreviousSpec
					default:
						return nil, 400, errors.New("invalid registryAuthFrom")
					}
					if source == nil {
						return nil, 400, errors.New("service has no previous spec")
					}
					if old := source.Task.GetContainer(); old != nil {
						ctr.PullOptions = old.PullOptions
					}
				}
			}
			req := &api.UpdateServiceRequest{ServiceID: s.ID, ServiceVersion: ver, Spec: &spec}
			if r.URL.Query().Get("rollback") == "previous" {
				req.Rollback = api.UpdateServiceRequest_PREVIOUS
			}
			_, err = c.UpdateService(ctx, req)
			return map[string]any{"Warnings": []string{}}, 200, err
		}
	case "tasks":
		if r.Method != "GET" {
			break
		}
		if len(parts) == 2 {
			id, err := taskID(ctx, c, parts[1])
			if err != nil {
				return nil, 404, err
			}
			v, err := c.GetTask(ctx, &api.GetTaskRequest{TaskID: id})
			if err != nil {
				return nil, 404, err
			}
			t, err := convert.TaskFromGRPC(*v.Task)
			return t, 200, err
		}
		if len(parts) == 1 {
			list := &api.ListTasksRequest_Filters{IDPrefixes: f.Get("id"), NamePrefixes: f.Get("name"), Runtimes: f.Get("runtime"), UpToDate: f.Contains("_up-to-date"), Labels: runopts.ConvertKVStringsToMap(f.Get("label"))}
			list.DesiredStates, err = filterStates[api.TaskState](f, "desired-state", api.TaskState_value)
			if err != nil {
				return nil, 400, err
			}
			for _, node := range f.Get("node") {
				if node == "self" {
					list.NodeIDs = append(list.NodeIDs, p.n.NodeID())
					continue
				}
				id, err := findNodeID(ctx, c, node)
				if err != nil {
					return nil, 404, err
				}
				list.NodeIDs = append(list.NodeIDs, id)
			}
			for _, key := range f.Get("service") {
				s, err := findService(ctx, c, key)
				if err != nil {
					return nil, 404, err
				}
				list.ServiceIDs = append(list.ServiceIDs, s.ID)
			}
			all, err := c.ListTasks(ctx, &api.ListTasksRequest{Filters: list})
			if err != nil {
				return nil, 500, err
			}
			out := []docker.Task{}
			for _, v := range all.Tasks {
				t, err := convert.TaskFromGRPC(*v)
				if err != nil {
					return nil, 500, err
				}
				out = append(out, t)
			}
			return out, 200, nil
		}
	}
	return nil, 404, errors.New("unknown Swarm operation")
}

func taskID(ctx context.Context, c api.ControlClient, key string) (string, error) {
	list, err := c.ListTasks(ctx, &api.ListTasksRequest{Filters: &api.ListTasksRequest_Filters{IDPrefixes: []string{key}}})
	if err != nil {
		return "", err
	}
	names := map[string]string{}
	for _, t := range list.Tasks {
		names[t.ID] = naming.Task(t)
	}
	if len(names) == 0 {
		// The key is no ID prefix. It can be a task name such as web.1.<id>.
		if list, err = c.ListTasks(ctx, &api.ListTasksRequest{}); err != nil {
			return "", err
		}
		for _, t := range list.Tasks {
			names[t.ID] = naming.Task(t)
		}
	}
	return resourceID(key, names)
}

func findNodeID(ctx context.Context, c api.ControlClient, key string) (string, error) {
	nodes, err := c.ListNodes(ctx, &api.ListNodesRequest{})
	if err != nil {
		return "", err
	}
	names := make(map[string]string, len(nodes.Nodes))
	for _, n := range nodes.Nodes {
		name := n.Spec.Annotations.Name
		if name == "" && n.Description != nil {
			name = n.Description.Hostname
		}
		names[n.ID] = name
	}
	return resourceID(key, names)
}
func filterStates[T ~int32](f filters.Args, key string, names map[string]int32) ([]T, error) {
	var states []T
	for _, v := range f.Get(key) {
		if v == "" {
			continue
		}
		n, ok := names[strings.ToUpper(v)]
		if !ok {
			return nil, status.Errorf(codes.InvalidArgument, "invalid %s: %s", key, v)
		}
		states = append(states, T(n))
	}
	return states, nil
}
func serviceMode(m docker.ServiceMode) string {
	switch {
	case m.Global != nil:
		return "global"
	case m.Replicated != nil:
		return "replicated"
	case m.ReplicatedJob != nil:
		return "replicated-job"
	case m.GlobalJob != nil:
		return "global-job"
	}
	return ""
}

func validateTaskResources(t *api.TaskSpec) error {
	if c := t.GetContainer(); c != nil && (c.OomScoreAdj < -1000 || c.OomScoreAdj > 1000) {
		return errors.New("OOM score adjustment must be between -1000 and 1000")
	}
	r := t.Resources
	if r == nil {
		return nil
	}
	if v := r.MemorySwappiness; v != nil && (v.Value < -1 || v.Value > 100) {
		return errors.New("memory swappiness must be -1 or between 0 and 100")
	}
	if v := r.SwapBytes; v != nil && (v.Value < -1 || v.Value > 0 && (r.Limits == nil || r.Limits.MemoryBytes <= 0 || r.Limits.MemoryBytes > v.Value)) {
		return errors.New("memory plus swap must be unlimited or at least the configured memory limit")
	}
	return nil
}
