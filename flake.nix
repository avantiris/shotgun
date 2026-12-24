{
  description = "shotgun - fast GPU video editor (and later DAW) for Linux/Wayland";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  # Native Access and Kontakt under Wine, and a yabridge built against the
  # same Wine (docs/spec/09-daw.md, "Kontakt"). It uses this flake's
  # nixpkgs, not the older one it pins: its Wine then had an older C
  # library than the system's graphics drivers, could load none of them
  # (no OpenGL, no Vulkan), and Kontakt's window stopped at "Failed to
  # initialize graphics backend for D3D11" (docs/spikes/s7-plugin-host.md).
  inputs.ni-wine.url = "github:selimbucher/native-instruments";
  inputs.ni-wine.inputs.nixpkgs.follows = "nixpkgs";

  # Packs a program and everything it needs into one AppImage file.
  inputs.nix-appimage.url = "github:ralismark/nix-appimage";

  outputs = { self, nixpkgs, ni-wine, nix-appimage }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      # The same package set with yabridge built against ni-wine's Wine.
      bridged = import ni-wine.inputs.nixpkgs {
        inherit system;
        overlays = [ ni-wine.overlays.yabridge ];
      };
      niWine = ni-wine.packages.${system}.default;

      # Everything the program runs as a separate process. Nothing of it
      # has to be installed on the system (feedback F14.2): the packaged
      # program and the dev shell both bring it along.
      version = (pkgs.lib.importTOML ./Cargo.toml).workspace.package.version;

      runtimeTools = baseToolsWith { inherit (pkgs) ffmpeg-full yt-dlp gifski git; } ++ musicTools;
      baseToolsWith = { ffmpeg-full, yt-dlp, gifski, git }: with pkgs; [
        ffmpeg-full # ffmpeg, ffprobe: import, proxies, export
        yt-dlp # links
        gifski # GIF export
        git # project history
        wl-clipboard
        xdg-utils # "Show in folder"
        bash
        coreutils
        curl # fetches the matting model on its first use
        sgMatte # "Cut out the person"
        sgSky # "Remove the sky"
      ];

      # What the AppImage has instead (docs/DECISIONS.md, "Release build"): ffmpeg-full
      # brings 1.6 GB along, desktop toolkits and speech voices among them.
      # This is the headless ffmpeg, which has every codec and filter the
      # program names, except the one for a sound's pitch.
      portableFfmpeg = (pkgs.ffmpeg-headless.override {
        withRubberband = true;
        withHtmlDoc = false;
        withManPages = false;
        withPodDoc = false;
        withTxtDoc = false;
      }).overrideAttrs { doCheck = false; };
      portableTools = baseToolsWith {
        ffmpeg-full = portableFfmpeg;
        git = pkgs.gitMinimal; # (without the commands written in Perl and Python)
        inherit (pkgs) yt-dlp;
        gifski = portableGifski;
      };
      # It is given frames through a pipe and never opens a video itself.
      portableGifski = pkgs.gifski.overrideAttrs {
        buildInputs = [ ];
        cargoBuildFeatures = [ ];
        doCheck = false;
      };

      # Cutting a person out of a video (docs/spikes/s8-matte.md): Robust
      # Video Matting on onnxruntime, as a program of its own so that the
      # editor neither links the runtime nor waits on it.
      sgMatte = pkgs.writeShellScriptBin "sg-matte" ''
        exec ${pkgs.python3.withPackages (p: [ p.onnxruntime p.numpy ])}/bin/python3 -I ${./tools/sg-matte.py} "$@"
      '';

      # Fonts for titles that come with the program (feedback F17.1): one
      # folder of TrueType and OpenType files, named `Family-Style`, which
      # the program finds through SHOTGUN_FONTS. A font that is chosen is
      # copied into the project, so a project never depends on this folder.
      # Only fonts under a free licence; the build fails for any other.
      sgFonts =
        let
          # `"A"` takes the file A.ttf (or .otf) of the package under that
          # name; `"A=B"` takes it as B.
          picked = with pkgs; [
            # Plain
            { from = inter; files = [ "InterVariable=Inter-Regular" ]; }
            { from = roboto; files = [ "Roboto-Light" "Roboto-Regular" "Roboto-Italic" "Roboto-Bold" "Roboto-Black" "RobotoCondensed-Regular" "RobotoCondensed-Bold" ]; }
            { from = montserrat; files = [ "Montserrat-Light" "Montserrat-Regular" "Montserrat-Bold" "Montserrat-Black" ]; }
            { from = poppins; files = [ "Poppins-Light" "Poppins-Regular" "Poppins-Bold" "Poppins-Black" ]; }
            { from = lato; files = [ "Lato-Regular" "Lato-Bold" "Lato-Black" ]; }
            { from = open-sans; files = [ "OpenSans-Regular" "OpenSans-Bold" "OpenSans-ExtraBold" ]; }
            { from = raleway; files = [ "Raleway-Regular" "Raleway-Bold" "Raleway-Black" ]; }
            { from = work-sans; files = [ "WorkSans-Regular" "WorkSans-Bold" ]; }
            { from = rubik; files = [ "Rubik-Regular" "Rubik-Bold" "Rubik-Black" ]; }
            { from = quicksand; files = [ "Quicksand-Regular" "Quicksand-Bold" ]; }
            { from = barlow; files = [ "Barlow-Regular" "Barlow-Bold" "BarlowCondensed-Bold" "BarlowCondensed-Black" ]; }
            # For headlines
            { from = oswald; files = [ "Oswald-Regular" "Oswald-Bold" ]; }
            { from = league-gothic; files = [ "LeagueGothic-Regular" "LeagueGothic-Condensed" ]; }
            { from = league-spartan; files = [ "LeagueSpartan-Regular" "LeagueSpartan-Bold" "LeagueSpartan-Black" ]; }
            { from = the-neue-black; files = [ "TheNeue-Black" ]; }
            { from = norwester-font; files = [ "norwester=Norwester-Regular" ]; }
            { from = chunk; files = [ "ChunkFive-Regular" ]; }
            { from = orbitron; files = [ "Orbitron Bold=Orbitron-Bold" "Orbitron Black=Orbitron-Black" ]; }
            { from = knewave; files = [ "knewave=Knewave-Regular" ]; }
            # With serifs
            { from = eb-garamond; files = [ "EBGaramond12-Regular=EB Garamond-Regular" "EBGaramond12-Italic=EB Garamond-Italic" ]; }
            { from = libre-baskerville; files = [ "LibreBaskerville-Regular" "LibreBaskerville-Italic" "LibreBaskerville-Bold" ]; }
            { from = merriweather; files = [ "Merriweather-Regular" "Merriweather-Bold" "Merriweather-Black" ]; }
            { from = cormorant; files = [ "CormorantGaramond-Regular" "CormorantGaramond-Bold" ]; }
            { from = libre-bodoni; files = [ "LibreBodoni-Regular" "LibreBodoni-Bold" ]; }
            { from = zilla-slab; files = [ "ZillaSlab-Regular" "ZillaSlab-Bold" ]; }
            { from = roboto-slab; files = [ "RobotoSlab-Regular" "RobotoSlab-Bold" ]; }
            # Typewriter and screen
            { from = jetbrains-mono; files = [ "JetBrainsMono-Regular" "JetBrainsMono-Bold" ]; }
            { from = courier-prime; files = [ "CourierPrime-Regular" "CourierPrime-Bold" ]; }
            { from = vt323; files = [ "VT323-Regular" ]; }
            # By hand
            { from = dancing-script; files = [ "DancingScript-Regular" "DancingScript-Bold" ]; }
            { from = comic-neue; files = [ "ComicNeue-Regular" "ComicNeue-Bold" ]; }
            { from = shantell-sans; files = [ "Shantell_Sans-Normal-Regular=ShantellSans-Regular" "Shantell_Sans-Normal-Bold=ShantellSans-Bold" ]; }
          ];
          licences = l: map (one: one.spdxId or one.shortName) (pkgs.lib.toList l);
          take = { from, files }:
            assert pkgs.lib.all (one: one.free or false) (pkgs.lib.toList from.meta.license);
            pkgs.lib.concatMapStringsSep "\n"
              (file:
                let parts = pkgs.lib.splitString "=" file;
                in "take ${from} ${pkgs.lib.escapeShellArg (builtins.head parts)} ${pkgs.lib.escapeShellArg (pkgs.lib.last parts)}")
              files
            + "\necho ${pkgs.lib.escapeShellArg "${from.pname or from.name}: ${toString (licences from.meta.license)}, ${from.meta.homepage or ""}"} >> $out/LICENCES.txt";
        in
        pkgs.runCommand "shotgun-fonts" { } ''
          mkdir -p $out
          take() {
            # (TrueType before OpenType where a package has both.)
            found=$(find -L "$1" -type f \( -name "$2.ttf" -o -name "$2.otf" \) | sort -t. -k2 -r | head -1)
            if [ -z "$found" ]; then echo "no font file $2 in $1" >&2; exit 1; fi
            cp "$found" "$out/$3.''${found##*.}"
          }
          ${pkgs.lib.concatMapStringsSep "\n" take picked}
        '';

      # The sky of a clip made transparent (docs/spikes/s9-sky.md): a model marks the
      # sky, the rest is sums on pictures, for which OpenCV is ten times
      # as fast as plain numpy.
      sgSky = pkgs.writeShellScriptBin "sg-sky" ''
        exec ${pkgs.python3.withPackages (p: [ p.onnxruntime p.numpy p.opencv4 ])}/bin/python3 -I ${./tools/sg-sky.py} "$@"
      '';

      # Windows plugins: Native Access / Kontakt and the bridge to them.
      musicTools = [
        niWine # ni, native-access
        bridged.yabridge
        bridged.yabridgectl
      ];

      # Libraries that are dlopen()ed at runtime (winit, wgpu, libva) and
      # therefore must be on LD_LIBRARY_PATH on NixOS.
      runtimeLibs = with pkgs; [
        wayland
        libxkbcommon
        vulkan-loader
        libGL
        libva
        libdrm
        pipewire
        alsa-lib
      ];

      # The program as built, with its launcher entry and icons, but without
      # the tools it runs: those are put around it below, so that the two
      # variants share one build.
      unwrapped = unwrappedWith { ffmpeg = pkgs.ffmpeg-full; };
      unwrappedWith = { ffmpeg }: pkgs.rustPlatform.buildRustPackage (cargoBuild { inherit ffmpeg; } // {
        pname = "shotgun";
        inherit version;
        src = pkgs.lib.cleanSourceWith {
          src = ./.;
          # Only what the build reads: a change to a document, a script or
          # this file does not build the program again.
          filter = path: type:
            let rel = pkgs.lib.removePrefix (toString ./. + "/") (toString path);
            in pkgs.lib.any (prefix: pkgs.lib.hasPrefix prefix rel) [ "Cargo." "crates" "assets" ".cargo" ];
        };
        cargoLock.lockFile = ./Cargo.lock;
        preBuild = ''
          tar --zstd -xf ${cargoDependenciesWith { inherit ffmpeg; }}/target.tar.zst
        '';
        # The entry in the desktop's launcher. Its file name is the window's
        # app id, which is how a Wayland desktop finds a window's icon.
        desktopItems = [
          (pkgs.makeDesktopItem {
            name = "shotgun";
            desktopName = "Shotgun";
            genericName = "Video editor";
            comment = "Video editor with a music workstation inside";
            exec = "shotgun";
            icon = "shotgun";
            categories = [ "AudioVideo" "Video" "Audio" "AudioVideoEditing" ];
            startupWMClass = "shotgun";
          })
        ];
        postInstall = ''
          icons=$out/share/icons/hicolor
          install -Dm644 assets/icon/shotgun.svg $icons/scalable/apps/shotgun.svg
          for size in 32 48 64 128 256 512; do
            mkdir -p $icons/''${size}x$size/apps
            resvg -w $size -h $size assets/icon/shotgun.svg $icons/''${size}x$size/apps/shotgun.png
          done
        '';
        meta = {
          description = "Video editor with a music workstation inside";
          homepage = "https://github.com/avantiris/shotgun";
          license = pkgs.lib.licenses.agpl3Only;
          platforms = [ system ];
          mainProgram = "shotgun";
        };
      });

      # How cargo is run, the same for the program and for its dependencies:
      # cargo only takes over what was built with the same flags and tools.
      cargoBuild = { ffmpeg }: {
        # The program, and the process its plugins run in (found beside it).
        cargoBuildFlags = [ "-p" "sg-app" "-p" "sg-plug" ];
        # The tests want media, a GPU and a sound server; they run in the dev shell.
        doCheck = false;
        nativeBuildInputs = with pkgs; [ pkg-config clang mold copyDesktopItems resvg zstd ];
        buildInputs = with pkgs; [
          ffmpeg
          pipewire
          alsa-lib
          libva
          libdrm
          wayland
          libxkbcommon
          vulkan-loader
          vulkan-headers
          fontconfig
          freetype
        ];
        LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
      };

      # The crates the program depends on, compiled: cargo's target directory
      # after building the workspace with nothing in its own crates. It stays
      # the same until a dependency changes, so a release compiles only the
      # program (docs/DECISIONS.md, "Release build").
      cargoDependenciesWith = { ffmpeg }:
        let
          # The workspace's own version changes with every release and must not
          # count here. It also keeps cargo from taking the empty crates for
          # the real ones, which have another version.
          own = ''version = "${version}"'';
          none = ''version = "0.0.0"'';
          lock = pkgs.lib.concatStringsSep "[[package]]" (map
            (entry:
              if pkgs.lib.hasInfix "\nsource = " entry then entry
              else builtins.replaceStrings [ own ] [ none ] entry)
            (pkgs.lib.splitString "[[package]]" (builtins.readFile ./Cargo.lock)));
          manifest = builtins.replaceStrings [ "[workspace.package]\n${own}" ] [ "[workspace.package]\n${none}" ]
            (builtins.readFile ./Cargo.toml);
          crates = builtins.attrNames (builtins.readDir ./crates);
          # A manifest names its program's file, or cargo finds src/main.rs or
          # src/lib.rs: whichever of them a crate has, it has here, empty.
          sources = [ "src/lib.rs" "src/main.rs" "src/bin/shotgun-plugin/main.rs" ];
          has = crate: file: builtins.pathExists (./crates + "/${crate}/${file}");
          empty = crate: pkgs.lib.concatMapStringsSep "\n"
            (file: ''
              install -D ${pkgs.writeText "empty.rs" (if file == "src/lib.rs" then "" else "fn main() {}\n")} "$out/crates/${crate}/${file}"
            '')
            (builtins.filter (has crate) sources);
        in
        assert pkgs.lib.hasInfix none manifest;
        pkgs.rustPlatform.buildRustPackage (cargoBuild { inherit ffmpeg; } // {
          pname = "shotgun-dependencies";
          version = "0";
          # Named as the program's source is: cargo's files hold the path.
          src = pkgs.runCommand "source" { } ''
            mkdir -p $out
            cp ${pkgs.writeText "Cargo.toml" manifest} $out/Cargo.toml
            cp ${pkgs.writeText "Cargo.lock" lock} $out/Cargo.lock
            cp -r ${./.cargo} $out/.cargo
            ${pkgs.lib.concatMapStringsSep "\n"
              (crate: ''
                install -D ${./crates + "/${crate}/Cargo.toml"} $out/crates/${crate}/Cargo.toml
                ${empty crate}
              '')
              crates}
          '';
          cargoLock.lockFileContents = lock;
          installPhase = ''
            mkdir $out
            tar --zstd -cf $out/target.tar.zst target
          '';
          # An archive: nothing to strip, patch or look through.
          dontFixup = true;
        });

      # The program with the tools it runs. `tools` is what it finds on its
      # PATH; `wrap` is added to the start script.
      shotgunWith = { program ? unwrapped, tools, wrap ? "" }: pkgs.symlinkJoin {
        pname = "shotgun";
        inherit version;
        paths = [ program ];
        nativeBuildInputs = [ pkgs.makeWrapper ];
        postBuild = ''
          # (What the library path was before: plugins are started with that one.)
          wrapProgram $out/bin/shotgun \
            --run 'export SHOTGUN_OUTER_LD_LIBRARY_PATH="''${LD_LIBRARY_PATH:-}"' \
            ${wrap} \
            --set-default SHOTGUN_FONTS ${sgFonts} \
            --prefix PATH : ${pkgs.lib.makeBinPath tools} \
            --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath runtimeLibs}
        '';
        inherit (program) meta;
      };

      shotgun = shotgunWith { tools = runtimeTools; };

      # For the AppImage, which also runs where there is no Nix:
      # - with a smaller ffmpeg (`portableFfmpeg`);
      # - without Wine and the bridge for Windows plugins (they would have
      #   to be built for an hour and make the file three times as large);
      # - with Mesa's graphics drivers, used only where the system has none
      #   this program can load (/run/opengl-driver is NixOS). The system's
      #   own drivers are built against another C library. Nvidia's driver
      #   is not in Mesa: such a machine needs Nix and `nix run` instead.
      portable = shotgunWith {
        program = unwrappedWith { ffmpeg = portableFfmpeg; };
        tools = portableTools;
        wrap = ''--run 'if [ ! -e /run/opengl-driver ]; then export XDG_DATA_DIRS="''${XDG_DATA_DIRS:-/usr/local/share:/usr/share}:${pkgs.mesa}/share"; export LIBVA_DRIVERS_PATH="''${LIBVA_DRIVERS_PATH:-${pkgs.mesa}/lib/dri}"; fi' '';
      };

      # What an AppImage starts: it puts the file's /nix/store where the
      # program expects it. nix-appimage's own mounts the wrong folder when
      # the system has no /nix/store, so no AppImage up to 0.5.0 started
      # without Nix installed ("cannot exec ...: No such file or directory").
      # The release workflow starts the file on such a system.
      appRun = nix-appimage.inputs.nixpkgs.legacyPackages.${system}.pkgsStatic.runCommandCC "AppRun" { } ''
        mkdir -p $out/mountroot
        substitute ${nix-appimage}/appruns/userns-chroot/main.c main.c \
          --replace-fail 'nix_from = strprintf("%s/nix", appdir)' 'nix_from = strprintf("%s/nix/store", appdir)'
        $CC main.c -o $out/AppRun
      '';
    in
    {
      # `nix build`, `nix run`, or put `packages.x86_64-linux.default` into
      # a system or home profile: the launcher entry and icon come with it.
      packages.${system} = {
        default = shotgun;
        inherit shotgun portable;
        # `nix build .#appimage`: one file that runs without installing.
        appimage = nix-appimage.lib.${system}.mkAppImage {
          program = "${portable}/bin/shotgun";
          apprun = appRun;
          pname = "shotgun-${version}-x86_64";
          squashfsArgs = [ "-comp" "zstd" "-Xcompression-level" "15" ];
        };
        # What the AppImage is made of that no public cache has and that stays
        # the same from release to release: the release workflow keeps it.
        release-inputs = pkgs.linkFarmFromDrvs "shotgun-release-inputs" [
          portableFfmpeg
          portableGifski
          sgFonts
          (cargoDependenciesWith { ffmpeg = portableFfmpeg; })
          (cargoDependenciesWith { ffmpeg = portableFfmpeg; }).cargoDeps
          nix-appimage.appimage-runtimes.${system}.appimage-type2-runtime
          appRun
        ];
      };

      apps.${system}.default = {
        type = "app";
        program = "${shotgun}/bin/shotgun";
        meta.description = shotgun.meta.description;
      };

      devShells.${system}.default = pkgs.mkShell {
        nativeBuildInputs = with pkgs; [
          # Rust toolchain
          cargo
          rustc
          clippy
          rustfmt
          rust-analyzer
          cargo-nextest
          # native build helpers (bindgen needs libclang, mold for fast links)
          pkg-config
          clang
          mold
          # external tools the app shells out to / we use for verification
          git-lfs
          grim
          vulkan-tools
          libva-utils
          mediainfo
        ];

        packages = runtimeTools;

        buildInputs = with pkgs; [
          ffmpeg-full
          pipewire
          alsa-lib
          libva
          libdrm
          wayland
          libxkbcommon
          vulkan-loader
          vulkan-headers
          fontconfig
          freetype
        ] ++ runtimeLibs;

        LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;

        shellHook = ''
          # The home disk is nearly full: keep all build output on the big drive.
          # An outer CARGO_TARGET_DIR wins, so spikes can use their own directory.
          export CARGO_TARGET_DIR=''${CARGO_TARGET_DIR:-/disk/shotgun-dev/target}
          export SHOTGUN_DEV_DIR=/disk/shotgun-dev
          export SHOTGUN_LIBRARY=''${SHOTGUN_LIBRARY:-/disk/shotgun}
          # A native plugin (instrument and effect) for the plugin host's tests.
          export SHOTGUN_TEST_VST3=${pkgs.surge-xt}/lib/vst3
          # The fonts for titles that come with the program.
          export SHOTGUN_FONTS=''${SHOTGUN_FONTS:-${sgFonts}}
          # Plugins run with the library path the system has, not this shell's
          # (crates/sg-plug: `Client::start`). The shell replaces the path, so: none.
          export SHOTGUN_OUTER_LD_LIBRARY_PATH=
          mkdir -p "$CARGO_TARGET_DIR" "$SHOTGUN_DEV_DIR/media" 2>/dev/null || true
        '';
      };
    };
}
