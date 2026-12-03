package main

import (
	"context"
	"github.com/docker/docker/api/types"
	"github.com/docker/docker/api/types/filters"
	docker "github.com/docker/docker/api/types/swarm"
	"github.com/docker/docker/daemon/cluster/convert"
	"github.com/moby/swarmkit/v2/api"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
	"net/http"
	"strings"
)

func resolveNetworks(ctx context.Context, c api.ControlClient, s *docker.ServiceSpec) error {
	if len(s.Networks)+len(s.TaskTemplate.Networks) == 0 {
		return nil
	}
	list, err := c.ListNetworks(ctx, &api.ListNetworksRequest{})
	if err != nil {
		return err
	}
	names := make(map[string]string, len(list.Networks))
	for _, n := range list.Networks {
		names[n.ID] = n.Spec.Annotations.Name
	}
	for _, nets := range [][]docker.NetworkAttachmentConfig{s.Networks, s.TaskTemplate.Networks} {
		for i := range nets {
			id, err := resourceID(nets[i].Target, names)
			if err != nil {
				return err
			}
			nets[i].Target = id
		}
	}
	return nil
}
func (p *peer) networks(ctx context.Context, c api.ControlClient, r *http.Request, parts []string, f filters.Args) (any, int, error) {
	if len(parts) == 2 && parts[1] == "create" && r.Method == "POST" {
		var input types.NetworkCreateRequest
		if err := decode(r, &input); err != nil {
			return nil, 400, err
		}
		spec := convert.BasicNetworkCreateToGRPC(input)
		created, err := c.CreateNetwork(ctx, &api.CreateNetworkRequest{Spec: &spec})
		if err != nil {
			return nil, 400, err
		}
		return types.NetworkCreateResponse{ID: created.Network.ID}, 201, nil
	}
	var available []*api.Network
	if c == nil {
		o := p.overlay
		if o != nil {
			o.mu.Lock()
			seen := map[string]bool{}
			add := func(a *api.NetworkAttachment) {
				if a != nil && a.Network != nil && !seen[a.Network.ID] {
					seen[a.Network.ID] = true
					available = append(available, a.Network)
				}
			}
			add(o.ingress)
			for _, t := range o.tasks {
				for _, a := range t.Networks {
					add(a)
				}
			}
			o.mu.Unlock()
		}
	} else {
		all, err := c.ListNetworks(ctx, &api.ListNetworksRequest{Filters: &api.ListNetworksRequest_Filters{IDPrefixes: f.Get("id"), NamePrefixes: f.Get("name")}})
		if err != nil {
			return nil, 500, err
		}
		available = all.Networks
	}
	names := map[string]string{}
	out := []types.NetworkResource{}
	for _, n := range available {
		v := convert.BasicNetworkFromGRPC(*n)
		names[n.ID] = v.Name
		prefix := func(key, value string) bool {
			values := f.Get(key)
			for _, s := range values {
				if strings.HasPrefix(value, s) {
					return true
				}
			}
			return len(values) == 0
		}
		// Every Swarm network is a custom network, as in Docker's type filter.
		custom := len(f.Get("type")) == 0 || f.ExactMatch("type", "custom")
		if custom && prefix("name", v.Name) && prefix("id", v.ID) && f.ExactMatch("scope", v.Scope) && f.ExactMatch("driver", v.Driver) && f.MatchKVList("label", v.Labels) {
			out = append(out, v)
		}
	}
	if len(parts) == 1 && r.Method == "GET" {
		return out, 200, nil
	}
	if len(parts) == 2 {
		id, err := resourceID(parts[1], names)
		if err != nil {
			return nil, 404, err
		}
		if r.Method == "GET" {
			for _, n := range available {
				if n.ID == id {
					v := convert.BasicNetworkFromGRPC(*n)
					err := p.networkContainers(&v)
					return v, 200, err
				}
			}
		}
		if r.Method == "DELETE" {
			_, err := c.RemoveNetwork(ctx, &api.RemoveNetworkRequest{NetworkID: id})
			return nil, 204, err
		}
	}
	return nil, 404, status.Error(codes.NotFound, "unknown network operation")
}
