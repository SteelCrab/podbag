"""Exercise the terminal dashboard in a private tmux session and Docker API socket."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import socketserver
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler

import tui_tools


def check_translations():
    repo = Path(__file__).resolve().parents[2]
    labels = json.loads((repo / "src/bin/podbag/tui/labels.json").read_text())
    # The tutorial navigation and empty-state wording differ between the interfaces.
    interface_copy = {"empty.containers.text", "nav.tutorials", "tutorial.empty"}
    for index, language in enumerate(("en", "ko", "ja", "zh-CN", "fil", "es", "vi", "ru")):
        desktop = json.loads((repo / "desktop-core/i18n" / (language + ".json")).read_text())
        for key, translations in labels.items():
            assert len(translations) == 8 and translations[index], (language, key)
            if key in desktop and key not in interface_copy:
                assert translations[index] == desktop[key], (language, key)


class Engine(socketserver.ThreadingUnixStreamServer):
    daemon_threads = True

    def __init__(self, path, handler=None):
        self.volumes = []
        self.requests = []
        self.imports = []
        self.created = None
        super().__init__(str(path), handler or Handler)


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, status, value):
        data = json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def image_archive(self):
        output = io.BytesIO()
        with tarfile.open(fileobj=output, mode="w") as tar:
            for path, value in [("manifest.json", [{"Config": "config.json", "RepoTags": ["demo:stable"]}]),
                                ("config.json", {"os": "linux", "rootfs": {"diff_ids": []}})]:
                data = json.dumps(value).encode()
                entry = tarfile.TarInfo(path)
                entry.size = len(data)
                tar.addfile(entry, io.BytesIO(data))
        return output.getvalue()

    def do_GET(self):
        path = self.path.split("?")[0]
        if path == "/images/get":
            self.server.requests.append(self.path)
            archive = self.image_archive()
            self.send_response(200)
            self.send_header("Content-Length", str(len(archive)))
            self.end_headers()
            self.wfile.write(archive)
        elif path.startswith("/images/") and path.endswith("/json") and path != "/images/json":
            if path == f"/images/{tui_tools.IMAGE}/json" or self.server.server_address.endswith("/docker.sock") or self.server.imports:
                self.reply(200, {"Id": tui_tools.IMAGE})
            else:
                self.reply(404, {"message": "No such image"})
        elif path == "/containers/json":
            self.reply(200, [{"Id": "abcd", "Names": ["/sleeping"], "Image": "demo:stable",
                              "State": "paused", "Status": "Paused"}])
        elif path == "/images/json":
            self.reply(200, [{"Id": tui_tools.IMAGE, "RepoTags": ["demo:first", "demo:stable"],
                              "RepoDigests": ["mirror/demo@sha256:abcdef"], "Size": 1500,
                              "PodbagCompression": {"Size": 600, "OriginalSize": 1500}}])
        elif path == "/version":
            supported = self.server.server_address.endswith("engine.sock")
            self.reply(200, {"PodbagImageFiles": supported, "PodbagImageLayerChanges": supported})
        elif path == f"/images/{tui_tools.IMAGE}/files":
            self.reply(200, {"total_bytes": 80, "shared_bytes": 60,
                             "layers": tui_tools.LAYERS,
                             "files": [{"path": "/etc/demo", "size": 60, "owners": 0, "layer": 1},
                                       {"path": "/app", "size": 20, "owners": 1, "layer": 0}],
                             "owner_groups": [[0, 1], [0]],
                             "images": [{"names": ["demo:stable"], "digest": tui_tools.IMAGE},
                                        {"names": [], "digest": "sha256:shared-owner"}]})
        elif path == f"/images/{tui_tools.IMAGE}/layer-changes":
            self.reply(200, [dict(tui_tools.LAYERS[0], files=[]),
                             dict(tui_tools.LAYERS[1], files=[
                                 {"path": "/etc/demo", "change": "modified"},
                                 {"path": "/etc/example", "change": "added"}])])
        elif path == "/containers/test-id/logs":
            self.reply(200, "")
        elif path == "/volumes":
            self.reply(200, {"Volumes": [{"Name": v, "Driver": "local"} for v in self.server.volumes]})
        elif path == "/networks":
            self.reply(200, [])
        elif path == "/_ping":
            self.reply(200, "OK")
        else:
            self.reply(404, {"message": "Unsupported fixture request"})

    def do_POST(self):
        if self.path == "/containers/create?name=test-container":
            self.server.created = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            self.reply(201, {"Id": "test-id"})
        elif self.path == "/containers/test-id/start":
            self.reply(204, {})
        elif self.path == "/images/load":
            archive = bytearray()
            while size := int(self.rfile.readline(), 16):
                archive.extend(self.rfile.read(size))
                self.rfile.readline()
            self.rfile.readline()
            self.server.imports.append(bytes(archive))
            self.reply(200, {"stream": "Loaded image"})
        elif self.path == "/volumes/create":
            name = json.loads(self.rfile.read(int(self.headers["Content-Length"])))["Name"]
            self.server.volumes.append(name)
            self.reply(201, {"Name": name})
        else:
            self.reply(404, {"message": "Unsupported fixture request"})

    def do_DELETE(self):
        self.server.requests.append(self.path)
        self.reply(200, {})


class TrainingCatalog(BaseHTTPRequestHandler):
    """Serve the repository's real course package on a private loopback port."""
    course = (Path(__file__).resolve().parents[2] /
              "tests/fixtures/training/web-service-recovery.podbag").read_bytes()

    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path == "/catalog.json":
            data = json.dumps({"format": "podbag-training-catalog-v1", "modules": [{
                "id": "web-service-recovery", "file": "recovery.podbag",
                "sha256": hashlib.sha256(self.course).hexdigest(),
            }]}).encode()
        elif self.path == "/recovery.podbag":
            data = self.course
        else:
            return self.send_error(404)
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def exercise(binary, root, engine, docker, catalog, smoke):
    socket = root / "tmux.sock"
    env = {**os.environ, "PODBAG_UI_DIR": str(root), "DOCKER_CONFIG": str(root),
           "PODBAG_NO_UPDATE_CHECK": "1", "PODBAG_BIN": str(root / "test-podbag"),
           "PODBAG_DESKTOP_BIN": str(root / "missing-desktop"),
           "PODBAG_MAC_HOME": str(root), "HOME": str(root), "DOCKER_HOST": "unix://" + docker.server_address,
           "XDG_DATA_HOME": str(root / "data"), "XDG_CACHE_HOME": str(root / "cache"),
           "BUILDX_CONFIG": str(root / "buildx"), "DOCKER_CONTEXT": "", "LANG": "C"}
    env["PODBAG_TRAINING_CATALOG"] = f"http://127.0.0.1:{catalog.server_address[1]}/catalog.json"
    terminal = root / ("osascript" if sys.platform == "darwin" else "test-terminal")
    tui_tools.program(terminal, '#!/bin/sh\nprintf "%s\\n" "$@" > "$PODBAG_UI_DIR/new-terminal"\n')
    env["TERMINAL"] = str(terminal)
    tui_tools.install(root)
    (root / "run").mkdir()
    (root / "run" / "docker.sock").symlink_to(root / "engine.sock")
    (root / "vm-state").write_text("running")
    (root / "test-podbag").write_text("""#!/bin/sh
case "$*" in
  'login --help') exit 0 ;;
  'login ghcr.io --username tester --password-stdin') [ "$(cat)" = "fixture-token" ] && touch "$PODBAG_UI_DIR/logged-in" ;;
  '--version') echo 'podbag 0.2.0' ;;
  'upgrade --check --json') echo '{"current":"0.2.0","latest":"0.3.0"}' ;;
  'upgrade --yes') echo 'fixture updated' > "$PODBAG_UI_DIR/updated"; cat "$PODBAG_UI_DIR/updated" ;;
  'vm stop') printf stopped > "$PODBAG_UI_DIR/vm-state" ;;
  'vm start'|'vm restart --yes') printf running > "$PODBAG_UI_DIR/vm-state" ;;
  'system config show') echo '{"path":"config.toml","text":"# initial"}' ;;
  'system config check') cat > "$PODBAG_UI_DIR/checked" ;;
  'system config apply') cat > "$PODBAG_UI_DIR/edited"; echo '{"path":"config.toml","text":"# saved"}' ;;
  'system registry-proxy') echo '{"mode":"direct","url":"","bypass":""}' ;;
  'system registry-proxy --set') cat > "$PODBAG_UI_DIR/proxy"; cat "$PODBAG_UI_DIR/proxy" ;;
  'system network-settings'*) printf '%s\n' "$@" > "$PODBAG_UI_DIR/network-args"; echo '{"preferences":{"defaultSubnet":"10.77.0.0/16","embeddedDns":false,"dnsFilter":"none"},"revision":"original","overrides":[]}' ;;
  'system compression --json') echo '{"mode":"off","after":60}' ;;
  'system compression idle --json') echo '{"mode":"idle","after":60}' ;;
  'vm sync list') echo '[{"name":"work","source":"/Users/work","conflicts":[]}]' ;;
  'vm sync now work') echo yes > "$PODBAG_UI_DIR/synced"; echo '{}' ;;
  'vm storage'*) printf '%s\n' "$*" > "$PODBAG_UI_DIR/disk-command"; echo '{"path":"fixture.img","exists":true,"configured":true,"editable":true,"sizeBytes":100,"allocatedBytes":64,"filesystemBytes":64,"growthPending":false,"maxSizeGib":1024}' ;;
  'vm status --json') printf '{"state":"%s","sharedPaths":{"next":["/Users/work"]},"resourcesEditable":true,"containers":2,"next":{"cpus":2,"memoryMiB":2048,"idleSeconds":60}}' "$(cat "$PODBAG_UI_DIR/vm-state")" ;;
  'vm set '*) echo "$*" > "$PODBAG_UI_DIR/vm-args"; echo 'fixture settings saved' ;;
  *) exit 1 ;;
esac
""")
    (root / "test-podbag").chmod(0o700)
    (root / "volume-api-tutorial.json").write_text("invalid old record")
    (root / "terminal.json").write_text('{"language":"en"}')
    kubectl = root / "kubectl"
    kubectl.write_text("""#!/bin/sh
case "$*" in
  'config get-contexts -o name') printf 'development\\nstaging\\n' ;;
  'config view'*) printf '{"name":"development","context":{"namespace":"apps"}}' ;;
  'api-versions '*) printf 'v1\\napps/v1\\nroute.openshift.io/v1\\n' ;;
  '--context=development --namespace=apps get pods web '*) printf '{"apiVersion":"v1","kind":"Pod","metadata":{"name":"web","uid":"1"},"spec":{}}' ;;
  '--context=staging --namespace=apps create '*) cat > "$PODBAG_UI_DIR/created.json"; printf '{"metadata":{"uid":"2"}}' ;;
  '--context=staging --namespace=apps get pods web '*) printf '{"metadata":{"uid":"2"}}' ;;
  *custom-columns*) printf 'Pod\\nRoute\\n' ;;
  'get routes.route.openshift.io storefront '*) printf '{"kind":"Route","metadata":{"name":"storefront","namespace":"apps"},"spec":{"host":"fresh.test","tls":{}}}' ;;
  'get routes.route.openshift.io '*) printf '{"items":[{"kind":"Route","metadata":{"name":"storefront","namespace":"apps"},"spec":{"host":"listed.test"}}]}' ;;
  'get pods web '*) printf '{"kind":"Pod","metadata":{"uid":"1","name":"web","namespace":"apps"}}' ;;
  'get pods '*) printf '{"items":[{"kind":"Pod","metadata":{"uid":"1","name":"web","namespace":"apps"},"status":{"phase":"Running"}}]}' ;;
  *) exit 1 ;;
esac
""")
    kubectl.chmod(0o700)
    env["PATH"] = str(root) + os.pathsep + env["PATH"]
    package = {"format": "podbag-volume-api-lab-v1", "starter": '{"answer":42}',
               "translations": {"en": {"title": "HTTP lesson", "goal": "Test a response.",
                                       "create": "Name a volume.", "write": "Write a response.",
                                       "serve": "Serve the file.", "request": "Read the response."}}}
    lesson = root / "http.podbag"
    lesson.write_text(json.dumps(package))

    def tmux(*args):
        return subprocess.check_output(["tmux", "-f", "/dev/null", "-S", str(socket), *args],
                                       text=True, env=env)

    def keys(*args):
        tmux("send-keys", "-t", "audit", *args)

    def click(label):
        view = tmux("capture-pane", "-p", "-t", "audit").splitlines()
        for y, line in enumerate(view, 1):
            if label in line:
                x = line.index(label) + 1
                tmux("send-keys", "-t", "audit", "-l", f"\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m")
                return
        raise AssertionError(f"No clickable {label!r} in {view!r}")

    def enter(text):
        tmux("send-keys", "-t", "audit", "-l", text)
        keys("Enter")

    def wait(text, timeout=8):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            view = tmux("capture-pane", "-p", "-t", "audit")
            if text in view:
                return
            time.sleep(0.04)
        raise AssertionError(f"Missing {text!r}\n{view}")

    def action(name):
        keys("a")
        wait("Settings")
        enter(name)

    def setting(name):
        action("Settings")
        wait("Language")
        enter(name)

    tmux("new-session", "-d", "-x", "115", "-y", "32", "-s", "audit", str(binary),
         "tui", "--engine", "unix://" + str(root / "engine.sock"))
    try:
        wait("sleeping")
        keys("a")
        wait("Enter ↵")
        click("Settings")
        click("Enter ↵")
        wait("Language")
        click("Esc ←")
        wait("a actions")
        if smoke:
            keys("q")
            return
        keys("d")
        wait("Stop and remove")
        keys("y")
        wait("Removed sleeping")
        assert engine.requests == ["/containers/abcd?force=1"]
        keys("N")
        wait("Removed sleeping")
        keys("Escape")
        wait("a actions")
        keys("2", "/")
        enter("stable")
        wait("demo:first")
        wait("sleeping")
        keys("3", "v")
        wait("Create volume")
        enter("test-data")
        wait("test-data")
        assert engine.volumes == ["test-data"]
        keys("a")
        wait("Kubernetes")
        enter("Kubernetes")
        wait("Install local Kubernetes")
        enter("Kubernetes resources")
        wait("Current context")
        keys("Enter")
        wait("All namespaces")
        keys("Enter")
        wait("Pods (1)")
        keys("Enter")
        wait("apps/web")
        keys("Enter")
        wait('"uid": "1"')
        keys("Escape")
        wait("apps/web")
        keys("Escape")
        wait("a actions")
        keys("F6")
        enter("Kubernetes resources")
        wait("Current context")
        keys("Enter")
        wait("All namespaces")
        keys("Enter")
        wait("Routes (1)")
        enter("Routes")
        wait("listed.test")
        keys("Enter")
        wait("Open in browser")
        keys("Enter")
        wait("fresh.test")
        keys("Enter")
        wait("Open in browser")
        keys("M-Left")
        wait("listed.test")
        keys("M-Right")
        wait("Open in browser")
        keys("Escape")
        wait("a actions")
        action("Migrate")
        wait("Kubernetes")
        enter("Kubernetes")
        wait("Current context")
        keys("Enter")
        wait("All namespaces")
        keys("Enter")
        wait("Pods (1)")
        keys("Enter")
        wait("apps/web")
        keys("Enter")
        wait("staging")
        keys("Enter")
        wait("Destination namespace")
        keys("Enter")
        wait("Start migration")
        keys("Down", "Enter")
        wait("destination resource has been verified")
        created = json.loads((root / "created.json").read_text())
        assert created["metadata"] == {"name": "web", "namespace": "apps"}
        keys("Enter")
        wait("a actions")

        keys("F7")
        wait("Engine")
        enter("Engine")
        wait("All local engines")
        enter("docker")
        wait("Images")
        enter("Images")
        wait("demo:stable")
        enter("stable")
        wait("Custom Unix socket")
        enter("Custom Unix socket")
        wait("unix://")
        enter(str(root / "engine.sock"))
        wait("Start migration")
        keys("Down", "Enter")
        wait("destination resource has been verified")
        assert len(engine.imports) == 1
        with tarfile.open(fileobj=io.BytesIO(engine.imports[0])) as result:
            assert "config.json" in result.getnames()
        keys("Enter")
        wait("a actions")

        tui_tools.exercise(root, engine, action, setting, wait, enter, keys)

        keys("b")
        wait("F7 Migrate")
        keys("]")
        wait("F7 Migrate")
        keys("b")
        wait("a actions")
        keys("2", "p", "F2")
        wait("Amazon ECR")
        enter("GitHub")
        wait("F3 login")
        keys("F3")
        wait("User")
        enter("tester")
        wait("Password or token")
        tmux("send-keys", "-t", "audit", "-l", "fixture-token")
        wait("••••")
        assert "fixture-token" not in tmux("capture-pane", "-p", "-t", "audit")
        keys("Enter")
        wait("Pull image")
        assert (root / "logged-in").exists()
        keys("Escape")
        wait("a actions")

        setting("Open a new terminal window")
        wait("a actions")
        # Linux launches the terminal asynchronously. Wait for the fixture to start.
        marker = root / "new-terminal"
        deadline = time.monotonic() + 8
        while not marker.is_file() and time.monotonic() < deadline:
            time.sleep(0.04)
        assert marker.is_file(), "The terminal launcher did not run"
        setting("Terminal command")
        wait("Terminal command")
        keys("Escape")
        wait("a actions")
        setting("System tray")
        wait("Install Podbag Desktop")
        keys("Escape")
        wait("a actions")

        setting("Updates")
        wait("Check for updates")
        enter("Check for updates")
        wait("0.3.0 is available")
        keys("Enter")
        wait("Update podbag")
        enter("Update podbag")
        wait("Cancel")
        keys("Down", "Enter")
        wait("fixture updated")
        assert (root / "updated").exists()
        keys("Enter")
        wait("a actions")

        if sys.platform == "darwin":
            # Podbag's native engine points only to our private socket.
            setting("Engine")
            wait("Connect")
            keys("Enter")
            wait("podman")
            enter("podbag")
            wait("sleeping")
            assert json.loads((root / "ui.json").read_text())["engine"] == "podbag"
            tui_tools.local_settings(root, setting, wait, enter, keys)
            keys("2", "M")
            wait("Space ✓")
            click("demo:first")
            click("demo:stable")
            click("Enter ↵")
            wait("Copy to podbag")
            keys("Down", "Enter")
            wait("a actions")
            assert len(engine.imports) == 2
            assert engine.imports[0] == engine.imports[1]
            assert "/images/get?names=demo%3Afirst&names=demo%3Astable" in docker.requests

            setting("Virtual machine")
            wait("Restart VM")
            enter("Apply")
            wait("vCPU")
            keys("C-u")
            enter("4")
            wait("MiB")
            keys("Enter")
            wait("Idle timeout")
            keys("Enter")
            wait("Restart now")
            keys("Enter")
            wait("4 vCPU")
            keys("Down", "Enter")
            wait("fixture settings saved")
            assert (root / "vm-args").read_text().strip() == "vm set --cpus 4 --memory 2048M --idle 60s"
            keys("Enter")
            wait("a actions")
            for verb in ("Restart VM", "Stop VM", "Start VM"):
                if verb == "Restart VM":
                    setting("Virtual machine")
                    wait(verb)
                    enter(verb)
                else:
                    wait("V " + verb)
                    keys("V")
                if verb != "Start VM":
                    wait("Containers that will stop: 2")
                    if verb == "Stop VM":
                        keys("Escape")
                        wait("V Stop VM")
                        assert (root / "vm-state").read_text() == "running"
                        keys("V")
                        wait("Containers that will stop: 2")
                    keys("Down", "Enter")
                wait("a actions")
                expected = "stopped" if verb == "Stop VM" else "running"
                assert (root / "vm-state").read_text() == expected
                if expected == "stopped":
                    setting("VM storage")
                    enter("Grow disk")
                    wait("New capacity")
                    enter("64")
                    wait("Cancel")
                    keys("Down", "Enter")
                    wait("VM storage updated")
                    assert (root / "disk-command").read_text().strip() == "vm storage grow 64"
                    keys("Enter")
                    wait("a actions")
        keys("a")
        wait("Tutorials")
        enter("Tutorials")
        wait("Recover a web server with logs")
        enter("site_title")
        wait("Start lab · TUI")
        wait("Start lab · CLI")
        enter("Progress")
        wait("Run the server with a missing setting")
        wait("SITE_TITLE")
        keys("Enter")
        wait("Remove module")
        enter("Remove module")
        wait("Cancel")
        keys("Down", "Enter")
        wait("podbag.dev/blog/")
        assert not (root / "tutorials/web-service-recovery.json").exists()
        enter("Refresh")
        wait("Recover a web server with logs")
        wait("podbag.dev/blog/")
        keys("Enter")
        wait("Choose file")
        enter(str(lesson))
        wait("Install module")
        keys("Down", "Enter")
        wait("Start lab")
        keys("Enter")
        wait("Name a volume.")
        keys("Enter")
        wait("Volume name")
        enter("practice")
        wait("Write a response.")
        keys("Enter")
        wait("response.json")
        keys("C-s")
        wait("Serve the file.")
        keys("Enter")
        wait("Read the response.")
        keys("Enter")
        wait("HTTP 200")
        wait('{"answer":42}')
        assert json.loads((root / "volume-api-tutorial.json").read_text())["complete"]
        keys("Enter")
        wait("End lab")
        enter("End lab")
        wait("Cancel")
        keys("Down", "Enter")
        wait("Lesson complete")
        keys("Escape")
        wait("a actions")
        setting("Engine")
        wait("Connect")
        keys("Enter")
        wait("Custom Unix socket")
        enter("Custom Unix socket")
        wait("unix://")
        enter(str(root / "offline.sock"))
        wait("offline.sock")
        keys("F9")
        wait("Language")
        enter("Language")
        wait("한국어")
        # System, English, Korean. Send keys through the terminal like a local user.
        keys("Down", "Down", "Enter")
        wait("컨테이너")
        keys("F9")
        wait("테마")
        enter("테마")
        wait("어둡게")
        enter("어둡게")
        wait("컨테이너")
        saved = json.loads((root / "terminal.json").read_text())
        assert saved["language"] == "ko" and saved["theme"] == "dark"
        keys("q")
    finally:
        subprocess.run(["tmux", "-S", str(socket), "kill-server"], capture_output=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--smoke", action="store_true", help="Open the dashboard and navigate settings")
    args = parser.parse_args()
    check_translations()
    with tempfile.TemporaryDirectory(prefix="pb-tui-", dir="/tmp") as tmp:
        root = Path(tmp)
        with (Engine(root / "engine.sock") as engine, Engine(root / "docker.sock") as docker,
              socketserver.ThreadingTCPServer(("127.0.0.1", 0), TrainingCatalog) as catalog):
            for server in (engine, docker, catalog):
                threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                exercise(args.binary.resolve(), root, engine, docker, catalog, args.smoke)
            finally:
                engine.shutdown()
                docker.shutdown()
                catalog.shutdown()
    if args.smoke:
        print("PASS: dashboard displays the engine and opens and closes settings")
        raise SystemExit(0)
    print("PASS: run container, scan image, extensions, models, builders and local clusters")
    print("PASS: resources, registry login, engine and Kubernetes migrations, updates and the HTTP lesson")
    if sys.platform == "darwin":
        print("PASS: engine selection, Docker image import and VM settings")
