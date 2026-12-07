{ pkgs, module }:
let
  openDesktop = pkgs.writeShellScript "open-podbag-desktop" ''
    set -eu
    podbag-desktop &
    app=$!
    trap 'kill "$app" 2>/dev/null || true' EXIT
    timeout 90 ${pkgs.xdotool}/bin/xdotool search --sync --onlyvisible --pid "$app"
  '';
in pkgs.testers.runNixOSTest {
  name = "podbag";
  nodes.machine = {
    imports = [ module ];
    programs.podbag.enable = true;
    programs.podbag.desktop.enable = true;
    users.users.tester.isNormalUser = true;
    hardware.graphics.enable = true;
  };

  testScript = ''
    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.succeed("podbag --version")
    assert "Nix manages" in machine.fail("podbag upgrade --yes 2>&1")
    machine.succeed("test -x /run/wrappers/bin/newuidmap && test -x /run/wrappers/bin/newgidmap")
    machine.succeed("grep '^tester:' /etc/subuid && grep '^tester:' /etc/subgid")
    machine.succeed("command -v pasta")
    machine.succeed("mkdir -p /tmp/rootfs/bin && cp ${pkgs.pkgsStatic.busybox}/bin/busybox /tmp/rootfs/bin")
    machine.succeed("cp -r /tmp/rootfs /home/tester/rootfs && chown -R tester:users /home/tester/rootfs")
    assert machine.succeed("podbag run --rm --network none --rootfs /tmp/rootfs /bin/busybox echo rootful").strip() == "rootful"
    assert machine.succeed("su - tester -c 'podbag run --rm --network none --rootfs ~/rootfs /bin/busybox id -u'").strip() == "0"
    network = machine.succeed("su - tester -c 'podbag run --rm --network bridge --rootfs ~/rootfs /bin/busybox ip -4 addr show eth0'")
    assert "inet " in network, network
    machine.succeed("test -r /run/current-system/sw/share/applications/podbag-desktop.desktop")
    machine.succeed("su - tester -c 'dbus-run-session -- ${pkgs.xvfb-run}/bin/xvfb-run -a ${openDesktop}'")
  '';
}
