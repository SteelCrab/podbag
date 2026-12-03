// The SwarmKit node uses Podbag's private Engine API to run assigned tasks.
package main

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"github.com/docker/cli/cli/command"
	"github.com/docker/cli/cli/command/config"
	netcmd "github.com/docker/cli/cli/command/network"
	"github.com/docker/cli/cli/command/node"
	"github.com/docker/cli/cli/command/secret"
	"github.com/docker/cli/cli/command/service"
	swarmcmd "github.com/docker/cli/cli/command/swarm"
	cliconfig "github.com/docker/cli/cli/config"
	configtypes "github.com/docker/cli/cli/config/types"
	"github.com/docker/cli/cli/flags"
	"github.com/docker/docker/client"
	"github.com/docker/docker/pkg/reexec"
	"github.com/spf13/cobra"
)

type paths struct{ data, run, podbag string }

func (p paths) socket() string   { return filepath.Join(p.run, "api.sock") }
func (p paths) settings() string { return filepath.Join(p.data, "node.json") }

type hints struct{ io.Writer }

func (w hints) Write(data []byte) (int, error) {
	dataOut := bytes.ReplaceAll(data, []byte("docker swarm "), []byte("podbag swarm "))
	if _, err := w.Writer.Write(dataOut); err != nil {
		return 0, err
	}
	return len(data), nil
}

func main() {
	if reexec.Init() {
		return
	}
	if err := run(); err != nil {
		fmt.Fprintln(os.Stderr, "podbag:", err)
		os.Exit(1)
	}
}
func run() error {
	if len(os.Args) < 5 {
		return errors.New("expected DATA RUNTIME PODBAG COMMAND")
	}
	p := paths{filepath.Join(os.Args[1], "swarmkit"), filepath.Join(os.Args[2], "swarmkit"), os.Args[3]}
	switch os.Args[4] {
	case "serve":
		return serve(p)
	case "ensure":
		return p.ensure()
	case "swarm", "service", "node", "stack", "secret", "config", "network":
		socket := p.socket()
		legacy := os.Getenv("PODBAG_LEGACY_SWARM_SOCKET")
		if legacy != "" {
			socket = legacy
		}
		api, err := client.NewClientWithOpts(client.WithHost("unix://"+socket), client.WithVersion("1.44"))
		if err != nil {
			return err
		}
		defer api.Close()
		var output io.Writer = os.Stdout
		if os.Args[4] == "swarm" {
			output = hints{os.Stdout}
		}
		cli, err := command.NewDockerCli(command.WithAPIClient(api), command.WithOutputStream(output))
		if err != nil {
			return err
		}
		root := &cobra.Command{Use: "podbag", SilenceUsage: true, SilenceErrors: true}
		if err = cli.Initialize(&flags.ClientOptions{Hosts: []string{"unix://" + socket}, ConfigDir: cliconfig.Dir(), LogLevel: "error"}); err != nil {
			return err
		}
		if encoded := os.Getenv("PODBAG_SWARM_CLI_AUTH"); encoded != "" {
			// Keep the login in this client only. The supervisor and its executor outlive the command.
			if err := os.Unsetenv("PODBAG_SWARM_CLI_AUTH"); err != nil {
				return err
			}
			data, err := base64.StdEncoding.DecodeString(encoded)
			if err != nil {
				return errors.New("invalid forwarded registry credentials")
			}
			var logins map[string]configtypes.AuthConfig
			if err := json.Unmarshal(data, &logins); err != nil {
				return errors.New("invalid forwarded registry credentials")
			}
			cfg := cli.ConfigFile()
			cfg.CredentialsStore = ""
			if cfg.AuthConfigs == nil {
				cfg.AuthConfigs = map[string]configtypes.AuthConfig{}
			}
			for registry, login := range logins {
				if registry == "docker.io" {
					registry = "https://index.docker.io/v1/"
				}
				delete(cfg.CredentialHelpers, registry)
				cfg.AuthConfigs[registry] = login
			}
		}
		groups := map[string]func(command.Cli) *cobra.Command{
			"network": netcmd.NewNetworkCommand, "swarm": swarmcmd.NewSwarmCommand, "service": service.NewServiceCommand,
			"node": node.NewNodeCommand, "stack": stackCommand,
			"secret": secret.NewSecretCommand, "config": config.NewConfigCommand,
		}
		group := groups[os.Args[4]](cli)
		root.PersistentPreRunE = func(cmd *cobra.Command, args []string) error {
			if legacy != "" {
				return nil
			}
			return p.ensure()
		}
		root.AddCommand(group)
		root.SetArgs(os.Args[4:])
		return root.Execute()
	default:
		return fmt.Errorf("unknown command %q", os.Args[4])
	}
}
func (p paths) ensure() error {
	if err := os.MkdirAll(p.run, 0700); err != nil {
		return err
	}
	if ping(p.socket()) {
		return nil
	}
	self, err := os.Executable()
	if err != nil {
		return err
	}
	log, err := os.OpenFile(filepath.Join(p.run, "node.log"), os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0600)
	if err != nil {
		return err
	}
	defer log.Close()
	child := exec.Command(self, os.Args[1], os.Args[2], p.podbag, "serve")
	child.Stdout, child.Stderr = log, log
	child.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	if err := child.Start(); err != nil {
		return err
	}
	done := make(chan error, 1)
	go func() { done <- child.Wait() }()
	for until := time.Now().Add(10 * time.Second); time.Now().Before(until); {
		if ping(p.socket()) {
			return nil
		}
		select {
		case err := <-done:
			if err != nil {
				return fmt.Errorf("SwarmKit exited: %w (see %s/node.log)", err, p.run)
			}
			// Another client acquired the supervisor lock.
			done = nil
		case <-time.After(50 * time.Millisecond):
		}
	}
	return fmt.Errorf("SwarmKit did not open %s (see %s/node.log)", p.socket(), p.run)
}
func ping(path string) bool {
	conn, err := net.DialTimeout("unix", path, 200*time.Millisecond)
	if err != nil {
		return false
	}
	defer conn.Close()
	return true
}
func serve(p paths) error {
	syscall.Umask(0077)
	if err := os.MkdirAll(p.run, 0700); err != nil {
		return err
	}
	lock, err := os.OpenFile(filepath.Join(p.run, "owner.lock"), os.O_CREATE|os.O_RDWR, 0600)
	if err != nil {
		return err
	}
	defer lock.Close()
	if err = syscall.Flock(int(lock.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); errors.Is(err, syscall.EWOULDBLOCK) {
		return nil
	} else if err != nil {
		return err
	}
	if err = os.Remove(p.socket()); err != nil && !os.IsNotExist(err) {
		return err
	}
	ln, err := net.Listen("unix", p.socket())
	if err != nil {
		return err
	}
	defer ln.Close()
	pidFile := filepath.Join(p.run, "owner.pid")
	if err = os.WriteFile(pidFile, []byte(fmt.Sprint(os.Getpid())), 0600); err != nil {
		return err
	}
	defer os.Remove(pidFile)
	ctx, cancel := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer cancel()
	peer := &peer{paths: p, stop: cancel}
	srv := &http.Server{Handler: peer, ReadHeaderTimeout: 10 * time.Second, ReadTimeout: 45 * time.Second, BaseContext: func(net.Listener) context.Context { return ctx }}
	// Serve executor requests while recovering a manager or waiting for its key.
	exited := make(chan error, 1)
	peer.mu.Lock()
	go func() { exited <- srv.Serve(ln) }()
	if err = peer.restore(); err != nil {
		peer.failure = err.Error()
	}
	peer.mu.Unlock()
	idleSince := time.Now()
	ticker := time.NewTicker(3 * time.Second)
	defer ticker.Stop()
	for {
		select {
		case <-ticker.C:
			peer.mu.Lock()
			idle := peer.cfg == nil
			if !idle {
				idleSince = time.Now()
				if err := peer.startEngine(); err != nil {
					fmt.Fprintln(os.Stderr, "executor:", err)
				} else if peer.n == nil && !peer.locked && !peer.missingIdentity() {
					if err := peer.resume(nil); err != nil {
						peer.failure = err.Error()
					}
				}
			}
			peer.mu.Unlock()
			if idle && time.Since(idleSince) >= 30*time.Second {
				cancel()
			}
		case <-ctx.Done():
			deadline, c := context.WithTimeout(context.Background(), 30*time.Second)
			defer c()
			_ = srv.Shutdown(deadline)
			peer.mu.Lock()
			defer peer.mu.Unlock()
			return peer.shutdown(deadline)
		case err := <-exited:
			return err
		}
	}
}
func fail(w http.ResponseWriter, code int, err error) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(code)
	_ = writeJSON(w, map[string]string{"message": err.Error()})
}
func versionless(path string) string {
	first, rest, ok := strings.Cut(strings.TrimPrefix(path, "/"), "/")
	if ok && strings.HasPrefix(first, "v1.") {
		return "/" + rest
	}
	return path
}
func decode(r *http.Request, out any) error {
	return readJSON(io.LimitReader(r.Body, 16<<20), out)
}
