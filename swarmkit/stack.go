package main

import (
	"context"
	"io"
	"time"

	"github.com/docker/cli/cli/command"
	"github.com/docker/cli/cli/command/service/progress"
	"github.com/docker/cli/cli/command/stack"
	"github.com/docker/docker/api/types"
	"github.com/docker/docker/api/types/filters"
	"github.com/docker/docker/api/types/swarm"
	"github.com/docker/docker/errdefs"
	"github.com/docker/docker/pkg/jsonmessage"
	"github.com/spf13/cobra"
)

func stackCommand(cli command.Cli) *cobra.Command {
	group := stack.NewStackCommand(cli)
	deploy, _, _ := group.Find([]string{"deploy"})
	detach := deploy.Flags().BoolP("detach", "d", true, "Exit before stack services converge")
	quiet := deploy.Flags().BoolP("quiet", "q", false, "Suppress progress output")
	originalDeploy := deploy.RunE
	deploy.RunE = func(cmd *cobra.Command, args []string) error {
		if err := originalDeploy(cmd, args); err != nil || *detach {
			return err
		}
		services, err := stackServices(cmd.Context(), cli, args[0])
		if err != nil {
			return err
		}
		for _, s := range services {
			reader, writer := io.Pipe()
			done := make(chan error, 1)
			go func() { done <- progress.ServiceProgress(cmd.Context(), cli.Client(), s.ID, writer) }()
			if *quiet {
				_, err = io.Copy(io.Discard, reader)
			} else {
				err = jsonmessage.DisplayJSONMessagesToStream(reader, cli.Out(), nil)
			}
			reader.Close()
			progressErr := <-done
			if err != nil {
				return err
			}
			if progressErr != nil {
				return progressErr
			}
		}
		return nil
	}
	remove, _, _ := group.Find([]string{"rm"})
	detachedRemove := remove.Flags().BoolP("detach", "d", true, "Exit before stack tasks stop")
	originalRemove := remove.RunE
	remove.RunE = func(cmd *cobra.Command, args []string) error {
		if *detachedRemove {
			return originalRemove(cmd, args)
		}
		pending := map[string]bool{}
		for _, name := range args {
			services, err := stackServices(cmd.Context(), cli, name)
			if err != nil {
				return err
			}
			for _, s := range services {
				tasks, err := cli.Client().TaskList(cmd.Context(), types.TaskListOptions{Filters: filters.NewArgs(filters.Arg("service", s.ID))})
				if err != nil {
					return err
				}
				for _, t := range tasks {
					pending[t.ID] = true
				}
			}
		}
		if err := originalRemove(cmd, args); err != nil {
			return err
		}
		ticker := time.NewTicker(200 * time.Millisecond)
		defer ticker.Stop()
		for len(pending) > 0 {
			for id := range pending {
				task, _, err := cli.Client().TaskInspectWithRaw(cmd.Context(), id)
				if errdefs.IsNotFound(err) {
					delete(pending, id)
					continue
				}
				if err != nil {
					return err
				}
				switch task.Status.State {
				case swarm.TaskStateComplete, swarm.TaskStateShutdown, swarm.TaskStateFailed, swarm.TaskStateRejected, swarm.TaskStateRemove, swarm.TaskStateOrphaned:
					delete(pending, id)
				}
			}
			if len(pending) > 0 {
				select {
				case <-ticker.C:
				case <-cmd.Context().Done():
					return cmd.Context().Err()
				}
			}
		}
		return nil
	}
	return group
}

func stackServices(ctx context.Context, cli command.Cli, name string) ([]swarm.Service, error) {
	return cli.Client().ServiceList(ctx, types.ServiceListOptions{Filters: filters.NewArgs(filters.Arg("label", "com.docker.stack.namespace="+name))})
}
