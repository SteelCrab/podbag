package main

import (
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"

	"github.com/docker/docker/api/types/mount"
	"github.com/moby/swarmkit/v2/agent"
	"github.com/moby/swarmkit/v2/api"
	"github.com/moby/swarmkit/v2/template"
	"golang.org/x/sys/unix"
)

// Keep plaintext in memory. Both paths belong to this store and survive a node process restart.
func (p paths) taskFilesRoot() (string, error) {
	base := p.run
	var fs unix.Statfs_t
	if err := unix.Statfs(base, &fs); err != nil {
		return "", err
	}
	if fs.Type == unix.TMPFS_MAGIC {
		return filepath.Join(base, "task-files"), nil
	}
	if err := unix.Statfs("/dev/shm", &fs); err != nil {
		return "", err
	}
	if fs.Type != unix.TMPFS_MAGIC {
		return "", errors.New("Swarm secret and config files require a tmpfs")
	}
	return p.sharedTaskFilesRoot(), nil
}

// A read-only bind retains noexec. Use a store-private executable tmpfs when a
// service marks a config executable and the regular memory mount forbids it.
func (p paths) execTaskFilesRoot() (string, error) {
	root := filepath.Join(p.run, "executable-task-files")
	if err := privateTaskDir(root); err != nil {
		return "", err
	}
	var fs unix.Statfs_t
	if err := unix.Statfs(root, &fs); err != nil {
		return "", err
	}
	if fs.Type != unix.TMPFS_MAGIC || fs.Flags&unix.ST_NOEXEC != 0 {
		if err := unix.Mount("podbag-task-configs", root, "tmpfs", unix.MS_NODEV|unix.MS_NOSUID, "mode=0700"); err != nil {
			return "", fmt.Errorf("executable Swarm configs require an executable tmpfs in the node runtime directory: %w", err)
		}
	}
	return root, nil
}

func (p paths) sharedTaskFilesRoot() string {
	id := sha256.Sum256([]byte(p.data))
	return filepath.Join("/dev/shm", fmt.Sprintf("podbag-swarm-%d-%x", os.Geteuid(), id[:16]))
}

func privateTaskDir(root string) error {
	if err := os.Mkdir(root, 0700); err != nil && !os.IsExist(err) {
		return err
	}
	info, err := os.Lstat(root)
	if err != nil {
		return err
	}
	if !info.IsDir() || info.Mode().Perm() != 0700 || info.Sys().(*syscall.Stat_t).Uid != uint32(os.Geteuid()) {
		return errors.New("Swarm task files directory must be private to the node account")
	}
	return nil
}

func (o *overlay) taskFiles(ctx context.Context, task *api.Task) (dir string, mounts []mount.Mount, err error) {
	spec := task.Spec.GetContainer()
	if spec == nil || len(spec.Secrets)+len(spec.Configs) == 0 {
		return "", nil, nil
	}
	root, err := o.paths.taskFilesRoot()
	if err != nil {
		return "", nil, err
	}
	if err = privateTaskDir(root); err != nil {
		return "", nil, err
	}
	prefix := "task-"
	for _, cfg := range spec.Configs {
		if f := cfg.GetFile(); f != nil && f.Mode.Perm()&0111 != 0 {
			var fs unix.Statfs_t
			if err := unix.Statfs(root, &fs); err != nil {
				return "", nil, err
			}
			if fs.Flags&unix.ST_NOEXEC != 0 {
				root, err = o.paths.execTaskFilesRoot()
				if err != nil {
					return "", nil, err
				}
				prefix = "task-exec-"
			}
			break
		}
	}
	path, err := os.MkdirTemp(root, prefix)
	if err != nil {
		return "", nil, err
	}
	defer func() {
		if err != nil {
			_ = os.RemoveAll(path)
		}
	}()
	desc, err := o.Executor.Describe(ctx)
	if err != nil {
		return "", nil, err
	}
	deps := template.NewTemplatedDependencyGetter(agent.Restrict(o.dependencies, task), task, desc)
	add := func(target *api.FileTarget, base string, data []byte) error {
		dest := target.Name
		if dest == "" || strings.Contains("/"+dest+"/", "/../") {
			return errors.New("invalid Swarm file target")
		}
		if !filepath.IsAbs(dest) {
			dest = filepath.Join(base, dest)
		}
		source := filepath.Join(path, strconv.Itoa(len(mounts)))
		file, err := os.OpenFile(source, os.O_RDWR|os.O_CREATE|os.O_EXCL, 0600)
		if err != nil {
			return err
		}
		defer file.Close()
		if _, err = file.Write(data); err != nil {
			return err
		}
		uid, err := fileOwner(target.UID)
		if err != nil {
			return err
		}
		gid, err := fileOwner(target.GID)
		if err != nil {
			return err
		}
		if err := file.Chmod(target.Mode.Perm()); err != nil {
			return err
		}
		if os.Geteuid() == 0 {
			if err := file.Chown(uid, gid); err != nil {
				return err
			}
		} else if uid != 0 || gid != 0 {
			// The store helper enters the same UID/GID mapping as the container.
			// Pass the file descriptor so the helper never resolves a secret path.

			op := fmt.Sprintf(`{"op":"swarm_file_owner","uid":%d,"gid":%d}`, uid, gid)
			cmd := exec.CommandContext(ctx, o.paths.podbag, "__store", op)
			cmd.Stdin = file
			if err = cmd.Run(); err != nil {
				return fmt.Errorf("set mapped Swarm file owner %d:%d: %w", uid, gid, err)
			}
		}
		mounts = append(mounts, mount.Mount{Type: mount.TypeBind, Source: source, Target: dest, ReadOnly: true})
		return nil
	}
	for _, ref := range spec.Secrets {
		if target := ref.GetFile(); target != nil {
			secret, err := deps.Secrets().Get(ref.SecretID)
			if err != nil {
				return "", nil, err
			}
			if err := add(target, "/run/secrets", secret.Spec.Data); err != nil {
				return "", nil, err
			}
		}
	}
	for _, ref := range spec.Configs {
		if target := ref.GetFile(); target != nil {
			config, err := deps.Configs().Get(ref.ConfigID)
			if err != nil {
				return "", nil, err
			}
			if err := add(target, "/", config.Spec.Data); err != nil {
				return "", nil, err
			}
		}
	}
	return path, mounts, nil
}

func fileOwner(id string) (int, error) {
	if id == "" {
		return 0, nil
	}
	n, err := strconv.ParseUint(id, 10, 32)
	return int(n), err
}

func (p paths) removeTaskFiles() error {
	execRoot := filepath.Join(p.run, "executable-task-files")
	for _, root := range []string{filepath.Join(p.run, "task-files"), p.sharedTaskFilesRoot(), execRoot} {
		if _, err := os.Lstat(root); os.IsNotExist(err) {
			continue
		} else if err != nil {
			return err
		}
		if err := privateTaskDir(root); err != nil {
			return err
		}
		if root == execRoot {
			var dir, parent unix.Stat_t
			if err := unix.Stat(root, &dir); err != nil {
				return err
			}
			if err := unix.Stat(p.run, &parent); err != nil {
				return err
			}
			if dir.Dev != parent.Dev {
				if err := unix.Unmount(root, 0); err != nil {
					return err
				}
			}
		}
		if err := os.RemoveAll(root); err != nil {
			return err
		}
	}
	return nil
}
