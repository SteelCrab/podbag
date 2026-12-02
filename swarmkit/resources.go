package main

import (
	"context"
	"net/http"
	"strings"

	"github.com/docker/docker/api/types/filters"
	docker "github.com/docker/docker/api/types/swarm"
	"github.com/docker/docker/daemon/cluster/convert"
	"github.com/moby/swarmkit/v2/api"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

func resourceID(key string, resource map[string]string) (string, error) {
	if _, ok := resource[key]; ok {
		return key, nil
	}
	exact := ""
	for id, name := range resource {
		if name != key {
			continue
		}
		if exact != "" {
			return "", status.Error(codes.InvalidArgument, "ambiguous name")
		}
		exact = id
	}
	if exact != "" {
		return exact, nil
	}
	match := ""
	for id := range resource {
		if strings.HasPrefix(id, key) {
			if match != "" {
				return "", status.Error(codes.InvalidArgument, "ambiguous ID")
			}
			match = id
		}
	}
	if match == "" {
		return "", status.Error(codes.NotFound, "no such resource: "+key)
	}
	return match, nil
}

func configs(ctx context.Context, c api.ControlClient, r *http.Request, parts []string, f filters.Args) (any, int, error) {
	if len(parts) == 2 && parts[1] == "create" && r.Method == "POST" {
		var input docker.ConfigSpec
		if err := decode(r, &input); err != nil {
			return nil, 400, err
		}
		spec := convert.ConfigSpecToGRPC(input)
		v, err := c.CreateConfig(ctx, &api.CreateConfigRequest{Spec: &spec})
		if err != nil {
			return nil, 400, err
		}
		return map[string]string{"ID": v.Config.ID}, 201, nil
	}
	list, err := c.ListConfigs(ctx, &api.ListConfigsRequest{Filters: &api.ListConfigsRequest_Filters{IDPrefixes: f.Get("id"), NamePrefixes: f.Get("name")}})
	if err != nil {
		return nil, 500, err
	}
	if len(parts) == 1 && r.Method == "GET" {
		out := []docker.Config{}
		for _, v := range list.Configs {
			item := convert.ConfigFromGRPC(v)
			if f.MatchKVList("label", item.Spec.Labels) {
				out = append(out, item)
			}
		}
		return out, 200, nil
	}
	if len(parts) < 2 {
		return nil, 404, status.Error(codes.NotFound, "unknown operation")
	}
	names := make(map[string]string, len(list.Configs))
	for _, v := range list.Configs {
		names[v.ID] = v.Spec.Annotations.Name
	}
	id, err := resourceID(parts[1], names)
	if err != nil {
		return nil, 404, err
	}
	if len(parts) == 2 && r.Method == "GET" {
		v, err := c.GetConfig(ctx, &api.GetConfigRequest{ConfigID: id})
		if err != nil {
			return nil, 404, err
		}
		item := convert.ConfigFromGRPC(v.Config)
		return item, 200, nil
	}
	if len(parts) == 2 && r.Method == "DELETE" {
		_, err := c.RemoveConfig(ctx, &api.RemoveConfigRequest{ConfigID: id})
		return nil, 204, err
	}
	if len(parts) == 3 && parts[2] == "update" && r.Method == "POST" {
		ver, err := version(r)
		if err != nil {
			return nil, 400, err
		}
		var input docker.ConfigSpec
		if err := decode(r, &input); err != nil {
			return nil, 400, err
		}
		spec := convert.ConfigSpecToGRPC(input)
		_, err = c.UpdateConfig(ctx, &api.UpdateConfigRequest{ConfigID: id, ConfigVersion: ver, Spec: &spec})
		return nil, 200, err
	}
	return nil, 404, status.Error(codes.NotFound, "unknown operation")
}

func secrets(ctx context.Context, c api.ControlClient, r *http.Request, parts []string, f filters.Args) (any, int, error) {
	if len(parts) == 2 && parts[1] == "create" && r.Method == "POST" {
		var input docker.SecretSpec
		if err := decode(r, &input); err != nil {
			return nil, 400, err
		}
		spec := convert.SecretSpecToGRPC(input)
		v, err := c.CreateSecret(ctx, &api.CreateSecretRequest{Spec: &spec})
		if err != nil {
			return nil, 400, err
		}
		return map[string]string{"ID": v.Secret.ID}, 201, nil
	}
	list, err := c.ListSecrets(ctx, &api.ListSecretsRequest{Filters: &api.ListSecretsRequest_Filters{Names: f.Get("names"), IDPrefixes: f.Get("id"), NamePrefixes: f.Get("name")}})
	if err != nil {
		return nil, 500, err
	}
	if len(parts) == 1 && r.Method == "GET" {
		out := []docker.Secret{}
		for _, v := range list.Secrets {
			item := convert.SecretFromGRPC(v)
			item.Spec.Data = nil
			if f.MatchKVList("label", item.Spec.Labels) {
				out = append(out, item)
			}
		}
		return out, 200, nil
	}
	if len(parts) < 2 {
		return nil, 404, status.Error(codes.NotFound, "unknown operation")
	}
	names := make(map[string]string, len(list.Secrets))
	for _, v := range list.Secrets {
		names[v.ID] = v.Spec.Annotations.Name
	}
	id, err := resourceID(parts[1], names)
	if err != nil {
		return nil, 404, err
	}
	if len(parts) == 2 && r.Method == "GET" {
		v, err := c.GetSecret(ctx, &api.GetSecretRequest{SecretID: id})
		if err != nil {
			return nil, 404, err
		}
		item := convert.SecretFromGRPC(v.Secret)
		item.Spec.Data = nil
		return item, 200, nil
	}
	if len(parts) == 2 && r.Method == "DELETE" {
		_, err := c.RemoveSecret(ctx, &api.RemoveSecretRequest{SecretID: id})
		return nil, 204, err
	}
	if len(parts) == 3 && parts[2] == "update" && r.Method == "POST" {
		ver, err := version(r)
		if err != nil {
			return nil, 400, err
		}
		var input docker.SecretSpec
		if err := decode(r, &input); err != nil {
			return nil, 400, err
		}
		spec := convert.SecretSpecToGRPC(input)
		_, err = c.UpdateSecret(ctx, &api.UpdateSecretRequest{SecretID: id, SecretVersion: ver, Spec: &spec})
		return nil, 200, err
	}
	return nil, 404, status.Error(codes.NotFound, "unknown operation")
}
