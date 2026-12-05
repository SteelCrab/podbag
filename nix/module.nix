flake: { config, lib, pkgs, ... }:
let
  cfg = config.programs.podbag;
  packages = flake.packages.${pkgs.stdenv.hostPlatform.system};
in {
  options.programs.podbag = {
    enable = lib.mkEnableOption "the Podbag container engine";
    desktop.enable = lib.mkEnableOption "Podbag Desktop";
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [
      packages.podbag pkgs.passt pkgs.erofs-utils pkgs.iproute2 pkgs.iptables
    ] ++ lib.optional cfg.desktop.enable packages.podbag-desktop;
  };
}
