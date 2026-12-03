"""Fixtures and terminal input for the desktop workflows in podbag tui."""
import json
import sys


IMAGE = "sha256:" + "1a" * 32
LAYERS = [{"created_by": "COPY app", "diff_id": "sha256:base-layer"},
          {"created_by": "COPY demo", "diff_id": "sha256:source-layer"}]


def program(path, source):
    path.write_text(source)
    path.chmod(0o700)


def install(root):
    buildx = root / "buildx" / "instances"
    buildx.mkdir(parents=True)
    (buildx / "testbuilder").write_text(json.dumps({
        "Name": "testbuilder", "Driver": "docker-container",
        "Nodes": [{"Endpoint": "unix://" + str(root / "engine.sock")}],
    }))
    program(root / "docker", """#!/bin/sh
case "$*" in
  *'buildx version'*) echo 'buildx v0.30.0' ;;
  *'buildx inspect -- '*) printf 'Nodes:\\nName: demo\\nStatus: stopped\\n' ;;
  *'buildx inspect --bootstrap '*) echo started > "$PODBAG_UI_DIR/builder-started" ;;
  'info --format '*) echo '{"os":"linux","id":"fixture"}' ;;
  *) exit 1 ;;
esac
""")
    program(root / "kind", """#!/bin/sh
case "$1" in
  get) exit 0 ;;
  create) if [ -f "$PODBAG_UI_DIR/pause-create" ]; then
      touch "$PODBAG_UI_DIR/creating"
      for _ in 1 2 3 4 5 6 7 8 9 10; do [ -f "$PODBAG_UI_DIR/pause-create" ] || break; sleep 1; done
    fi
    while [ "$1" != "--kubeconfig" ]; do shift; done; touch "$2" ;;
  delete) exit 0 ;;
  *) exit 1 ;;
esac
""")
    report = {"SchemaVersion": 2, "ArtifactType": "container_image", "Results": [{
        "Target": "alpine", "Packages": [{"Name": "libdemo", "Version": "1"}],
        "Vulnerabilities": [{"VulnerabilityID": "DEMO-1", "PkgName": "libdemo",
                             "InstalledVersion": "1", "FixedVersion": "2", "Severity": "HIGH"}]}]}
    program(root / "trivy", "#!/bin/sh\nwhile [ \"$1\" != --output ]; do shift; done\n"
            + "printf '%s' '" + json.dumps(report) + "' > \"$2\"\n")
    # The runner deliberately clears PATH and chooses a private port and model store.
    program(root / "ollama", f"#!{sys.executable}\n" + r"""
from http.server import BaseHTTPRequestHandler
from socketserver import TCPServer
import os, json
class Handler(BaseHTTPRequestHandler):
    def reply(self, obj):
        body = json.dumps(obj).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        if self.path == "/api/version": return self.reply({"version":"fixture"})
        self.reply({"models":[{"name":"demo:latest","size":20}] if self.server.have else []})
    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/api/pull":
            assert data["model"] == "registry.ollama.ai/library/demo:latest"
            self.server.have = True
            return self.reply({"status":"success"})
        self.reply({"done":True,"response":"Fixture reply"})
host, port = os.environ["OLLAMA_HOST"].split(":")
# The loopback fixture only needs a listener. HTTPServer also looks up the hostname.
server = TCPServer((host, int(port)), Handler)
server.have = False
server.serve_forever()
""")
    (root / "extension.json").write_text(json.dumps({
        "apiVersion": 1, "id": "test.summary", "name": "Fixture extension", "version": "1",
        "description": "Test rendering", "permissions": ["engineSummary"],
        "content": [{"type": "text", "text": "Fixture content"}, {"type": "engineSummary"}],
    }))


def image_details(action, wait, enter, keys):
    action("Image details")
    wait("Tags and digests")
    wait("Compressed: 600B (1.5kB before)")
    wait("60% smaller")
    enter("Tags and digests")
    enter("abcdef")
    wait("mirror/demo@sha256:abcdef")
    keys("Escape")
    wait("demo:stable")
    keys("Escape")
    wait("Layers")
    enter("Files")
    wait("Shared with other images: 60B")
    enter("/etc/demo")
    enter("Selected file")
    wait("Images sharing this file: 2")
    wait("sha256:shared-owner")
    wait("Build command: COPY demo")
    keys("Escape")
    wait("Source layer 2 of 2")
    enter("Source layer")
    wait("Layer 2 of 2")
    wait("sha256:source-layer")
    wait("Modified · /etc/demo")
    wait("Added · /etc/example")
    keys("Escape")
    wait("Selected file")
    keys("Escape")
    wait("Total file data")
    enter("/app")
    enter("Selected file")
    wait("Only this image uses this file.")
    keys("Escape")
    wait("Selected file")
    keys("Escape")
    wait("Total file data")
    keys("Escape")
    wait("Tags and digests")
    enter("Layers")
    enter("COPY app")
    wait("No files were added or modified")
    keys("Escape")
    wait("COPY demo")
    keys("Escape")
    wait("Tags and digests")
    keys("Escape")
    wait("a actions")

    action("Scan image")
    wait("Trivy")
    keys("Down", "Enter")
    wait("Installed packages (1)")
    wait("Critical 0 · High 1 · Medium 0 · Low 0 · Unknown 0")
    enter("Vulnerabilities")
    wait("DEMO-1")
    keys("Escape")
    wait("Installed packages (1)")
    keys("Escape")
    wait("a actions")


def exercise(root, engine, action, setting, wait, enter, keys):
    keys("2")
    wait("demo:first")
    action("Run container")
    wait("demo:first")
    keys("Enter")
    wait("Restart policy")
    enter("Name")
    enter("test-container")
    wait("test-container")
    enter("Ports")
    enter("Add port")
    wait("Host port")
    keys("Enter")
    enter("53")
    enter("udp")
    wait("0:53/udp")
    enter("Back")
    enter("Environment variables")
    wait("KEY=VALUE")
    keys("MODE=test", "C-s")
    enter("Volumes")
    enter("Add volume")
    wait("Volume name or host path")
    enter("sample-data")
    enter("/data")
    enter("Yes")
    wait("sample-data")
    enter("Back")
    enter("Command")
    wait("Enter")
    keys("echo 'two words'", "Enter")
    enter("Remove when it stops")
    enter("Yes")
    enter("Run container")
    wait("Logs: test-container")
    assert engine.created["Image"] == "demo:first"
    assert engine.created["Cmd"] == ["echo", "two words"]
    assert engine.created["Env"] == ["MODE=test"]
    host = engine.created["HostConfig"]
    assert host["AutoRemove"] and host["Mounts"] == [{
        "Type":"volume","Source":"sample-data","Target":"/data","ReadOnly":True}]
    assert host["PortBindings"]["53/udp"][0]["HostPort"] == ""
    keys("Escape")
    wait("a actions")

    image_details(action, wait, enter, keys)

    action("Extensions")
    enter("Install manifest")
    wait("Manifest file path")
    enter(str(root / "extension.json"))
    wait("Cancel")
    keys("Down", "Enter")
    wait("Disabled")
    enter("Fixture extension")
    enter("Enable")
    wait("Enabled")
    enter("Fixture extension")
    enter("Extension view")
    wait("Fixture content")
    wait("Allow engine summary")
    keys("Enter")
    wait("Enabled")
    enter("Fixture extension")
    enter("Allow this view")
    enter("Yes")
    wait("Enabled")
    enter("Fixture extension")
    enter("Extension view")
    wait("Containers: 1")
    keys("Enter")
    enter("Fixture extension")
    enter("Remove")
    wait("Cancel")
    keys("Down", "Enter")
    wait("Install manifest")
    keys("Escape")
    wait("a actions")

    action("Models")
    wait("Start runner")
    keys("Enter")
    # The runner itself allows 12 seconds for startup before requesting model status.
    wait("Pull model", timeout=30)
    enter("Pull model")
    wait("Ollama model name")
    enter("demo")
    wait("demo:latest")
    enter("demo:latest")
    enter("Run model")
    wait("Prompt")
    keys("hello", "C-s")
    wait("Fixture reply")
    keys("Enter")
    wait("Stop runner")
    enter("Stop runner")
    wait("Runner stopped")
    keys("Escape")
    wait("a actions")

    setting("Builders")
    wait("testbuilder")
    enter("testbuilder")
    wait("Use builder")
    enter("Start")
    wait("testbuilder")
    assert (root / "builder-started").exists()
    keys("Escape")
    wait("a actions")

    action("Kubernetes")
    enter("Install local Kubernetes")
    if sys.platform == "darwin":
        enter("Separate local Docker")
    wait("Kubernetes version")
    enter("v1.35.0")
    wait("Node count")
    keys("Enter")
    wait("Create cluster")
    (root / "pause-create").touch()
    keys("Down", "Enter")
    wait("Continue in background")
    keys("Escape")
    wait("a actions")
    setting("Local Kubernetes")
    wait("Continue in background")
    (root / "pause-create").unlink()
    wait("Cluster created")
    keys("Enter")
    wait("a actions")
    action("Kubernetes")
    wait("Manage local cluster")
    enter("Manage local cluster")
    enter("Details")
    wait('"ready": true')
    wait('"version": "v1.35.0"')
    keys("Enter")
    enter("Reset cluster")
    wait("workloads")
    keys("Down", "Enter")
    wait("Cluster created")
    keys("Enter")
    enter("Manage local cluster")
    enter("Remove")
    wait("workloads")
    keys("Down", "Enter")
    wait("Cluster removed")
    keys("Enter")
    wait("Install local Kubernetes")
    keys("Escape")
    wait("a actions")


def local_settings(root, setting, wait, enter, keys):
    setting("Engine configuration")
    enter("Edit file")
    wait("# initial")
    keys("C-u")
    keys("# saved", "C-s")
    wait("Validate")
    enter("Validate")
    wait("configuration is valid")
    assert (root / "checked").read_text() == "# saved"
    keys("Enter")
    enter("Apply")
    wait("Cancel")
    keys("Down", "Enter")
    wait("Configuration saved")
    assert json.loads((root / "edited").read_text()) == {"original":"# initial","text":"# saved"}
    keys("Enter")
    wait("a actions")

    setting("Network")
    enter("Edit file")
    wait("Default IPv4 subnet")
    keys("C-u")
    enter("10.88.0.0/16")
    wait("IPv4 and IPv6")
    keys("Enter")
    wait("embedded DNS")
    keys("Enter")
    wait("Reload saved settings")
    enter("Apply")
    wait("Cancel")
    keys("Down", "Enter")
    wait("Network settings saved")
    args = (root / "network-args").read_text().splitlines()
    assert args[-2:] == ["--expect-revision", "original"]
    assert json.loads(args[args.index("--set")+1])["defaultSubnet"] == "10.88.0.0/16"
    keys("Enter")
    wait("a actions")

    setting("Registry proxies")
    enter("Manual proxy")
    wait("Proxy URL")
    enter("http://127.0.0.1:3128")
    wait("Bypass proxy")
    enter("localhost")
    wait("Cancel")
    keys("Down", "Enter")
    wait("settings saved")
    assert json.loads((root / "proxy").read_text())["bypass"] == "localhost"
    keys("Enter")
    wait("a actions")

    setting("Compress idle images")
    enter("Yes")
    wait('"idle"')
    keys("Enter")
    wait("a actions")

    setting("Shared folders")
    enter("Add folder")
    wait("Add folder")
    enter("/Users/second")
    wait("/Users/second")
    enter("Apply")
    enter("At the next start")
    wait("Cancel")
    keys("Down", "Enter")
    wait("fixture settings saved")
    assert (root / "vm-args").read_text().strip() == "vm set --share /Users/work --share /Users/second"
    keys("Enter")
    wait("a actions")

    setting("Synchronized shares")
    enter("work")
    enter("Sync now")
    wait("Add synchronized share")
    assert (root / "synced").is_file()
    keys("Escape")
    wait("a actions")
