package main

import (
	"context"
	"fmt"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/moby/swarmkit/v2/ca"
	"github.com/moby/swarmkit/v2/ca/testutils"
)

// Exercise the public CLI with a real mutual-TLS CFSSL signer. Each node has a
// private store, runtime directory and ephemeral control port.
func TestExternalCA(t *testing.T) {
	bin := os.Getenv("PODBAG_SWARM_TEST_BIN")
	if bin == "" {
		t.Skip("set PODBAG_SWARM_TEST_BIN to the Linux Podbag executable")
	}
	dir, err := os.MkdirTemp("", "pb-ca-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	newAddr := func() string {
		l, e := net.Listen("tcp", "127.0.0.1:0")
		if e != nil {
			t.Fatal(e)
		}
		a := l.Addr().String()
		l.Close()
		return a
	}
	command := func(node string, args ...string) (string, error) {
		ctx, cancel := context.WithTimeout(context.Background(), 80*time.Second)
		defer cancel()
		cmd := exec.CommandContext(ctx, bin, append([]string{"swarm"}, args...)...)
		base := filepath.Join(dir, node)
		cmd.Env = append(os.Environ(), "PODBAG_DATA_DIR="+base+"/data", "PODBAG_RUNTIME_DIR="+base+"/run", "PODBAG_CONFIG_DIR="+base+"/config")
		data, err := cmd.Output()
		if e, ok := err.(*exec.ExitError); ok {
			err = fmt.Errorf("%s: %w: %s", args[0], err, e.Stderr)
		}
		return strings.TrimSpace(string(data)), err
	}
	run := func(node string, args ...string) string {
		t.Helper()
		s, e := command(node, args...)
		if e != nil {
			t.Fatal(e)
		}
		return s
	}
	manager := newAddr()
	run("manager", "init", "--advertise-addr", manager, "--listen-addr", manager)
	t.Cleanup(func() {
		if _, e := command("manager", "leave", "--force"); e != nil {
			t.Error(e)
		}
	})
	root, err := ca.CreateRootCA("podbag-swarm-ca")
	if err != nil {
		t.Fatal(err)
	}
	signer, err := root.Signer()
	if err != nil {
		t.Fatal(err)
	}
	certFile, keyFile := filepath.Join(dir, "ca.crt"), filepath.Join(dir, "ca.key")
	if err = os.WriteFile(certFile, signer.Cert, 0600); err != nil {
		t.Fatal(err)
	}
	if err = os.WriteFile(keyFile, signer.Key, 0600); err != nil {
		t.Fatal(err)
	}
	run("manager", "ca", "--rotate", "-q", "--ca-cert", certFile, "--ca-key", keyFile)
	external, err := testutils.NewExternalSigningServer(root, dir)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = external.Stop() })
	if err = external.EnableCASigning(); err != nil {
		t.Fatal(err)
	}
	run("manager", "ca", "--rotate", "-q", "--ca-cert", certFile, "--external-ca", "protocol=cfssl,url="+external.URL)
	before := atomic.LoadUint64(&external.NumIssued)
	token := run("manager", "join-token", "-q", "worker")
	worker := newAddr()
	run("worker", "join", "--token", token, "--listen-addr", worker, "--advertise-addr", worker, manager)
	t.Cleanup(func() {
		if _, e := command("worker", "leave"); e != nil {
			t.Error(e)
		}
	})
	if atomic.LoadUint64(&external.NumIssued) <= before {
		t.Fatal("the external CA did not sign the worker certificate")
	}
}
