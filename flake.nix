{
  description = "Podbag for NixOS";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.11";

  outputs = { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      forLinux = lib.genAttrs [ "x86_64-linux" "aarch64-linux" ];
    in {
      packages = forLinux (system:
        let packages = import ./nix/packages.nix nixpkgs.legacyPackages.${system};
        in packages // { default = packages.podbag; });

      nixosModules.default = import ./nix/module.nix self;

      checks = forLinux (system: {
        nixos = import ./nix/test.nix {
          pkgs = nixpkgs.legacyPackages.${system};
          module = self.nixosModules.default;
        };
      });
    };
}
