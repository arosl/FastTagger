{
  # FastTagger built from source with Nix, for machines that build from source (SPEC.md §18.2). It builds the
  # crates of Cargo.lock with cargo and downloads nothing else; it needs no release, no signing and no tag, and
  # it does not replace the signed deliverables or Gate P.
  description = "FastTagger: a desktop app to tag photos, built from source";

  # The Rust is the one of rust-toolchain.toml (1.99.1): nixpkgs' own rustc, from nixpkgs' binary cache. The
  # nixpkgs of flake.lock has 1.99.1. macOS here means Apple silicon only (SPEC.md §1.1 Targets): there is no
  # Intel Mac system, and so no older nixpkgs and no Rust overlay for it.
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      eachSystem = f: lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      wanted = (lib.importTOML ./rust-toolchain.toml).toolchain.channel;
      # nixpkgs' Rust where it is new enough; otherwise the evaluation stops and says what to do.
      newEnough = pkgs: lib.versionAtLeast pkgs.rustc.version wanted;
      rustPlatformOf =
        pkgs:
        if newEnough pkgs then
          pkgs.rustPlatform
        else
          throw "FastTagger needs Rust ${wanted} (rust-toolchain.toml), and the locked nixpkgs has ${pkgs.rustc.version}: run `nix flake update nixpkgs`.";

      # What the window opens at run time on Linux (dlopen): the GL loader, Wayland, X11, the keyboard
      # map and fontconfig (the system fonts of other scripts). They go into the RUNPATH of the binary,
      # not into LD_LIBRARY_PATH, so the programs that FastTagger starts (xdg-open, dbus-send, the
      # user's image viewer) are not given Nix's libraries.
      runtimeLibsOf =
        pkgs: with pkgs; [
          libGL
          libxkbcommon
          wayland
          fontconfig
          libx11
          libxcb
          libxcursor
          libxi
          libxrandr
        ];

      # The icon of the launchers, made by the build (the repository tracks no image file, SPEC.md §17.8):
      # the shape that theme::app_icon() draws for the window, a label with a hole on the accent #2B56C6,
      # with the label's corners turned by 45 degrees about the centre.
      iconOf =
        pkgs:
        pkgs.writeText "fasttagger.svg" ''
          <svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 64 64">
            <rect width="64" height="64" rx="12" fill="#2B56C6"/>
            <path fill="#FFFFFF" fill-rule="evenodd" d="M36.243 54.627L54.627 36.243L33.414 15.029L22.101 15.029L15.029 22.101L15.029 33.414Z M27.622 24.222A3.4 3.4 0 1 0 20.822 24.222A3.4 3.4 0 1 0 27.622 24.222Z"/>
          </svg>
        '';

      fasttaggerOf =
        pkgs:
        let
          manifest = lib.importTOML ./Cargo.toml;
        in
        (rustPlatformOf pkgs).buildRustPackage {
          pname = "fasttagger";
          inherit (manifest.workspace.package) version;
          # The workspace and nothing else: no plan, no tools, no acceptance records.
          src = lib.fileset.toSource {
            root = ./.;
            fileset = lib.fileset.unions [
              ./Cargo.toml
              ./Cargo.lock
              ./crates
            ];
          };
          cargoLock = {
            lockFile = ./Cargo.lock;
            # The egui and winit of the craft apps ([patch.crates-io] in Cargo.toml), at their exact
            # revisions in Cargo.lock.
            outputHashes = {
              "ecolor-0.37.0" = "sha256-xzgBk6K1X/MZ8WUlIdy+r/0cf1FDkhJJuwQHZX+WY9U=";
              "winit-0.30.13" = "sha256-+67bk7cqhM5VHqROL3PeghmhKJvlPIxhU73ay45vaxw=";
            };
          };
          # The program only, without optional features (not ui-test).
          cargoBuildFlags = [
            "--package"
            "fasttagger"
          ];
          # The tests need the oracle's runtime and run outside Nix; checks.runs below runs the
          # built program.
          doCheck = false;
          # SQLite built in, as in every other build of FastTagger and in its tests (rusqlite's `bundled`).
          # nixpkgs' cargo hook asks for the system's SQLite instead, which this build does not have.
          preBuild = ''
            export LIBSQLITE3_SYS_USE_PKG_CONFIG=0
          '';

          meta = {
            description = "Desktop app to tag photos with keywords, captions and titles";
            license = lib.licenses.mit;
            mainProgram = "fasttagger";
            platforms = systems;
          };
        };

      # FastTagger.app, made by tools/make_app.sh, the one recipe of the .app for the Homebrew cask, the
      # release and this flake. The script builds nothing: it puts the given program into
      # the bundle with packaging/macos/Info.plist, the version of Cargo.toml and the icon that
      # tools/make_icon.py draws. Its PATH is these tools and no others, so that the build is the same with
      # or without Nix's sandbox: no Apple codesign. rcodesign (apple-codesign,
      # MPL-2.0; a build tool that is not part of the package) signs the bundle ad hoc, as codesign
      # does on a Mac: the bundle identifier and the sealed resources. nixpkgs' sigtool (MIT) signs Mach-O
      # files only, no bundles.
      appSource = lib.fileset.toSource {
        root = ./.;
        fileset = lib.fileset.unions [
          ./tools/make_app.sh
          ./tools/make_icon.py
          ./packaging/macos/Info.plist
          ./Cargo.toml
          ./LICENSE
          ./THIRD_PARTY_LICENSES
        ];
      };
      # The command that makes FOLDER/FastTagger.app of the program.
      makeAppOf = pkgs: program: folder: ''
        PATH=${
          lib.makeBinPath [
            pkgs.coreutils
            pkgs.gnused
            pkgs.gawk
            pkgs.python3
            pkgs.rcodesign
          ]
        } ${pkgs.bash}/bin/bash ${appSource}/tools/make_app.sh --binary ${program}/bin/fasttagger --out ${folder}
      '';

      # The package: the program, and around it what a desktop needs to find it: on macOS FastTagger.app, on
      # Linux the desktop entry and the icon. Apart from the Rust build above, so that this part is quick to
      # build again.
      packageOf =
        pkgs:
        let
          program = fasttaggerOf pkgs;
          inherit (pkgs) mesa;
        in
        if pkgs.stdenv.hostPlatform.isDarwin then
          # $out/Applications is where nix-darwin, home-manager and `nix profile` take a package's apps
          # from (docs/INSTALL.md, "Linux and macOS with Nix"). The program stays in $out/bin for the terminal.
          pkgs.runCommand "fasttagger-${program.version}"
            {
              inherit (program) meta version;
              passthru.unwrapped = program;
            }
            ''
              install -Dm755 ${program}/bin/fasttagger $out/bin/fasttagger
              ${makeAppOf pkgs program "$out/Applications"}
            ''
        else
          pkgs.runCommand "fasttagger-${program.version}"
            {
              nativeBuildInputs = [
                pkgs.makeWrapper
                pkgs.patchelf
              ];
              inherit (program) meta version;
              passthru.unwrapped = program;
            }
            ''
              # The libraries above into the RUNPATH of a copy of the program.
              install -Dm755 ${program}/bin/fasttagger $out/bin/fasttagger
              patchelf --add-rpath ${lib.makeLibraryPath (runtimeLibsOf pkgs)} $out/bin/fasttagger

              # The GL driver. On NixOS the system's driver is in /run/opengl-driver, and the GL loader finds
              # it there. Another distribution has no driver that Nix's loader can use, so there the window
              # is drawn with this flake's Mesa (the hardware driver of Intel and AMD graphics, otherwise in
              # software). The window is drawn through EGL, so the EGL vendor is all the GL loader is told;
              # Mesa takes its hardware drivers from the two folders. The variables are set only where
              # /run/opengl-driver is missing (and only where the user has not set them); the programs that
              # FastTagger starts inherit them there.
              wrapProgram $out/bin/fasttagger \
                --run 'if [ ! -e /run/opengl-driver ]; then
                  export __EGL_VENDOR_LIBRARY_FILENAMES="''${__EGL_VENDOR_LIBRARY_FILENAMES:-${mesa}/share/glvnd/egl_vendor.d/50_mesa.json}"
                  export LIBGL_DRIVERS_PATH="''${LIBGL_DRIVERS_PATH:-${mesa}/lib/dri}"
                  export GBM_BACKENDS_PATH="''${GBM_BACKENDS_PATH:-${mesa}/lib/gbm}"
                fi'

              # The launchers (GNOME, KDE and others) find FastTagger by its desktop entry and its icon. The
              # entry starts the program by its full path, so it needs nothing on the PATH of the session.
              install -Dm644 ${./packaging/linux/fasttagger.desktop} $out/share/applications/fasttagger.desktop
              substituteInPlace $out/share/applications/fasttagger.desktop \
                --replace-fail "Exec=fasttagger" "Exec=$out/bin/fasttagger"
              install -Dm644 ${iconOf pkgs} $out/share/icons/hicolor/scalable/apps/fasttagger.svg
            '';
    in
    {
      packages = eachSystem (pkgs: rec {
        fasttagger = packageOf pkgs;
        default = fasttagger;
      });

      apps = eachSystem (pkgs: {
        default = {
          type = "app";
          program = lib.getExe self.packages.${pkgs.stdenv.hostPlatform.system}.default;
          meta.description = "The FastTagger window";
        };
      });

      checks = eachSystem (
        pkgs:
        let
          fasttagger = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        in
        {
          default = fasttagger;
          # The built program starts and answers. (Its self-test is no check here: it refuses its test
          # write where the build's folder keeps no extended attributes, as some build machines' do. Run
          # `fasttagger --selftest` where it is installed.)
          runs = pkgs.runCommand "fasttagger-runs" { } ''
            ${lib.getExe fasttagger} --version | grep -qx "fasttagger ${fasttagger.version}"
            ${lib.getExe fasttagger} --help | grep -q "^Usage: fasttagger"
            touch $out
          '';
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          # The desktop entry is valid, and the launchers find the icon that it names.
          desktop = pkgs.runCommand "fasttagger-desktop-entry" { nativeBuildInputs = [ pkgs.desktop-file-utils ]; } ''
            desktop-file-validate ${fasttagger}/share/applications/fasttagger.desktop
            test -f ${fasttagger}/share/icons/hicolor/scalable/apps/fasttagger.svg
            touch $out
          '';
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
          # FastTagger.app: its program answers, its Info.plist names it and the version, its icon is there,
          # and the bundle is signed ad hoc with the bundle identifier and sealed resources (the signature
          # that codesign --verify --strict needs, which the linker's alone does not give).
          app = pkgs.runCommand "fasttagger-app" { nativeBuildInputs = [ pkgs.python3 pkgs.rcodesign ]; } ''
            contents=${fasttagger}/Applications/FastTagger.app/Contents
            $contents/MacOS/fasttagger --version | grep -qx "fasttagger ${fasttagger.version}"
            python3 -I -c '
            import plistlib, sys
            p = plistlib.load(open(sys.argv[1], "rb"))
            assert p["CFBundleExecutable"] == "fasttagger", p
            assert p["CFBundleShortVersionString"] == sys.argv[2], p
            ' $contents/Info.plist ${fasttagger.version}
            test -s $contents/Resources/FastTagger.icns
            test -s $contents/_CodeSignature/CodeResources
            rcodesign print-signature-info ${fasttagger}/Applications/FastTagger.app >signature.yaml
            grep -qx "          identifier: io.github.arosl.fasttagger" signature.yaml
            grep -q "'Resources (3): " signature.yaml
            grep -q "flags: CodeSignatureFlags(.*ADHOC" signature.yaml
            touch $out
          '';
        }
      );

      # `nix develop`: the Rust of rust-toolchain.toml with clippy and rustfmt, and the window's libraries
      # for `cargo run`.
      devShells = eachSystem (pkgs: {
        default = pkgs.mkShell {
          packages =
            assert newEnough pkgs || throw "FastTagger needs Rust ${wanted} (rust-toolchain.toml), and the locked nixpkgs has ${pkgs.rustc.version}: run `nix flake update nixpkgs`.";
            with pkgs;
            [
              cargo
              rustc
              clippy
              rustfmt
            ];
          env = lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
            LD_LIBRARY_PATH = lib.makeLibraryPath (runtimeLibsOf pkgs);
          };
        };
      });
    };
}
