pkgs:
let
  inherit (pkgs) lib;
  inherit ((builtins.fromTOML (builtins.readFile ../Cargo.toml)).package) version;
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml ../Cargo.lock ../build.rs ../src ../desktop ../desktop-core ../ui ../swarmkit ../labs
      ../dev/ci/build-swarmkit.sh ../tests ../README.md ../LICENSE
    ];
  };
  common = {
    inherit src version;
    cargoLock.lockFile = ../Cargo.lock;
    # The runtime checks need a booted kernel with namespaces and cgroups.
    doCheck = false;
  };
  meta = {
    homepage = "https://podbag.dev";
    license = lib.licenses.asl20;
    platforms = [ "x86_64-linux" "aarch64-linux" ];
  };

  # The upstream SwarmKit build patches its private vendor tree. Supply its Go
  # modules as an offline proxy so that the same build script works in the sandbox.
  goModules = (pkgs.buildGoModule {
    pname = "podbag-swarmkit";
    inherit version;
    src = ../swarmkit;
    proxyVendor = true;
    vendorHash = "sha256-lGMDm6akUxfoqK0KyJiAisAvk1zYp85mMzRVcB+O5vA=";
  }).goModules;

  podbag = pkgs.pkgsStatic.rustPlatform.buildRustPackage (common // {
    pname = "podbag";
    cargoBuildFlags = [ "-p" "podbag" ];
    buildFeatures = [ "embed-swarmkit" ];
    nativeBuildInputs = [ pkgs.go pkgs.patch pkgs.installShellFiles ];
    GOPROXY = "file://${goModules}";
    GOSUMDB = "off";
    preBuild = ''
      export GOPATH="$TMPDIR/go" GOCACHE="$TMPDIR/go-cache"
    '';
    postInstall = ''
      installShellCompletion --cmd podbag \
        --bash <("$out/bin/podbag" completions bash) \
        --fish <("$out/bin/podbag" completions fish) \
        --zsh <("$out/bin/podbag" completions zsh)
    '';
    meta = meta // { mainProgram = "podbag"; };
  });

  podbag-desktop = pkgs.rustPlatform.buildRustPackage (common // {
    pname = "podbag-desktop";
    cargoBuildFlags = [ "-p" "podbag-desktop" ];
    buildFeatures = [ "podbag-desktop/linux-tray" ];
    nativeBuildInputs = [ pkgs.pkg-config pkgs.wrapGAppsHook3 ];
    buildInputs = [ pkgs.gtk3 pkgs.libayatana-appindicator ];
    dontWrapGApps = true;
    postInstall = ''
      mkdir -p "$out/libexec/podbag-desktop"
      mv "$out/bin/podbag-desktop" "$out/libexec/podbag-desktop/"
      ln -s ${podbag}/bin/podbag "$out/libexec/podbag-desktop/podbag"
      ln -s ${pkgs.kind}/bin/kind "$out/libexec/podbag-desktop/podbag-kind"
      install -Dm644 desktop/linux/podbag-desktop.desktop -t "$out/share/applications"
      install -Dm644 desktop/icons/128x128.png "$out/share/icons/hicolor/128x128/apps/podbag-desktop.png"
    '';
    # winit and the renderer load window-system and driver libraries at runtime.
    postFixup = ''
      makeWrapper "$out/libexec/podbag-desktop/podbag-desktop" "$out/bin/podbag-desktop" \
        "''${gappsWrapperArgs[@]}" \
        --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath (with pkgs; [
        libayatana-appindicator libxkbcommon libx11 libxcb libxi libxcursor
        libxrandr wayland libglvnd vulkan-loader
      ])}"
    '';
    meta = meta // { mainProgram = "podbag-desktop"; };
  });
in
{ inherit podbag podbag-desktop; }
