{
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  outputs = { nixpkgs, ... }:
    let
      system = "x86_64-linux";
      pkgs = import nixpkgs { inherit system; };
      pyInterp = pkgs.python312;
      pyPkgs = ps: [ ps.playwright ];
      python = pyInterp.withPackages pyPkgs;
      # devShell adds pytest; the only shipped Python runtime is the browser worker.
      devPython = pyInterp.withPackages (ps: pyPkgs ps ++ [ ps.pytest ]);
      src = ./.;
      # Upstream's static release avoids a second Rust toolchain/flake dependency tree.
      jscpd = pkgs.stdenvNoCC.mkDerivation rec {
        pname = "jscpd";
        version = "5.4.2";
        src = pkgs.fetchurl {
          url = "https://github.com/kucherenko/jscpd/releases/download/v${version}/jscpd-linux-x64-musl.tar.gz";
          hash = "sha256-XximtwtCEHgvw8QBx4C6mUondySc1E2X1vpGD2//RXA=";
        };
        sourceRoot = ".";
        dontBuild = true;
        dontStrip = true;
        installPhase = ''install -Dm755 jscpd "$out/bin/jscpd"'';
        doInstallCheck = true;
        installCheckPhase = ''"$out/bin/jscpd" --version'';
        meta = {
          mainProgram = "jscpd";
          license = pkgs.lib.licenses.mit;
          sourceProvenance = [ pkgs.lib.sourceTypes.binaryNativeCode ];
        };
      };
      # cargo-mutants 27.1.0 reflinks its scratch copy on btrfs without the source's mode, so
      # python/publicator-da-worker is no longer executable there and the baseline fails.
      # ponytail: drop the patch once upstream keeps modes after reflink.
      cargoMutants = pkgs.cargo-mutants.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ [ ./cargo-mutants-reflink-mode.patch ];
        # Every CI job builds the dev shell: upstream's suite would add minutes to each.
        doCheck = false;
      });
      browsers = pkgs.playwright-driver.browsers;
      # Keep the worker and static skill independent of the source-tree store path.
      runtimeAssets = pkgs.runCommand "publicator-runtime-assets" { } ''
        mkdir -p $out/python/publicator_da $out/skill
        cp ${src}/python/publicator_da/*.py $out/python/publicator_da/
        cp ${src}/.claude/skills/publish-deviantart/SKILL.md $out/skill/SKILL.md
      '';
      # Every pinned-browser launcher: a host LD_LIBRARY_PATH (e.g. a newer system alsa-lib)
      # breaks the pinned browsers against their own glibc.
      playwrightEnv = ''
        export PLAYWRIGHT_BROWSERS_PATH=${browsers}
        export PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS=true
        unset LD_LIBRARY_PATH
      '';
      # The Rust publisher starts this isolated Python Playwright protocol worker.
      rustWorker = pkgs.writeShellScriptBin "publicator-da-worker" ''
        export PYTHONPATH=${runtimeAssets}/python
        ${playwrightEnv}
        exec ${python}/bin/python -m publicator_da.worker "$@"
      '';
      rustSkill = "${runtimeAssets}/skill/SKILL.md";
      rustRuntime = [ pkgs.git pkgs.imagemagick pkgs.llmfit rustWorker ];
      desktopRuntime = [
        pkgs.libxkbcommon pkgs.wayland pkgs.libGL pkgs.vulkan-loader
        pkgs.libx11 pkgs.libxcursor pkgs.libxi pkgs.libxrandr pkgs.libxinerama pkgs.libxext
      ];
      wrapRustProgram = { package, binary, runtime, libraries ? [ ] }:
        pkgs.symlinkJoin {
          name = package.name;
          paths = [ package ];
          meta.mainProgram = binary;
          nativeBuildInputs = [ pkgs.makeWrapper ];
          postBuild = ''
            wrapProgram $out/bin/${binary} \
              --prefix PATH : ${pkgs.lib.makeBinPath runtime} \
              --set PUBLICATOR_WORKER ${rustWorker}/bin/publicator-da-worker \
              --set PUBLICATOR_SKILL ${rustSkill} \
              ${pkgs.lib.optionalString (libraries != [ ]) ''
                --set-default WGPU_BACKEND vulkan \
                --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath libraries}
              ''}
          '';
        };
      rustCliUnwrapped = pkgs.rustPlatform.buildRustPackage {
        pname = "publicator-rust-cli";
        version = "0.1.0";
        src = ./.;
        cargoLock.lockFile = ./Cargo.lock;
        cargoBuildFlags = [ "--no-default-features" "--bin" "publicator" ];
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.openssl ];
        doCheck = false;
      };
      rustDesktopUnwrapped = pkgs.rustPlatform.buildRustPackage {
        pname = "publicator-rust-desktop";
        version = "0.1.0";
        src = ./.;
        cargoLock.lockFile = ./Cargo.lock;
        # Prefer Vulkan with Iced's tiny-skia fallback. Probing EGL can panic before fallback.
        cargoBuildFlags = [ "--features" "gpu" "--bin" "publicator-ui" ];
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.openssl ] ++ desktopRuntime;
        doCheck = false;
      };
      rustCli = wrapRustProgram {
        package = rustCliUnwrapped;
        binary = "publicator";
        runtime = rustRuntime;
      };
      rustDesktop = wrapRustProgram {
        package = rustDesktopUnwrapped;
        binary = "publicator-ui";
        # Calendar actual-URL links run xdg-open.
        runtime = rustRuntime ++ [ pkgs.xdg-utils ];
        libraries = desktopRuntime;
      };
      # Installed closures, not Cargo asset injection: run the wrappers from an unrelated
      # directory with an empty environment, so dev-shell tools and checkout paths cannot help.
      packageSmoke = pkgs.runCommand "publicator-package-smoke" { } ''
        set -euo pipefail
        work=$(mktemp -d)
        cd "$work"
        clean() { env -i PATH=${pkgs.coreutils}/bin "$@"; }
        zeros=$(printf '0%.0s' $(seq 128))
        printf '[{"uuid":"00000000-0000-4000-8000-000000000001","state":"PICKED","title":"","description":"","submissionTimestamp":1700000000,"files":[{"basename":"a.png","sha512sum":"%s"}],"apparitions":[]}]' \
          "$zeros" > publications.json
        clean ${rustCli}/bin/publicator validate --data-dir "$work" > validate.out
        grep -qx Valid validate.out
        # The CLI wrapper's own worker and skill must agree.
        sed '$s/^exec .*/exec "$PUBLICATOR_WORKER" --check-steps --skill "$PUBLICATOR_SKILL"/' \
          ${rustCli}/bin/publicator > steps
        chmod +x steps
        clean ./steps > steps.out
        grep -q 'steps in sync with the skill' steps.out
        clean ${rustDesktop}/bin/publicator-ui --help > help.out
        grep -q -- --data-dir help.out
        # The desktop wrapper's own environment must supply a working URL opener; a fake
        # $BROWSER records the request instead of opening a browser.
        sed '$s/^exec .*/exec xdg-open "$@"/' ${rustDesktop}/bin/publicator-ui > opener
        printf '#!${pkgs.runtimeShell}\nprintf "%%s\\n" "$1" > %s/opened\n' "$work" > browser
        chmod +x opener browser
        clean BROWSER="$work/browser" ./opener https://example.test/art/1
        grep -qx https://example.test/art/1 opened
        touch $out
      '';
      # `nix run .#NAME` is `publicator NAME`; the wrapper already supplies the runtime.
      rustCommand = name: {
        type = "app";
        program = "${pkgs.writeShellScript name ''exec ${rustCli}/bin/publicator ${name} "$@"''}";
      };
      # A real, non-automated Firefox for one-time DeviantArt sign-in. Playwright
      # is blocked at login; the publisher copies this flake-pinned profile.
      login = {
        type = "app";
        program = "${pkgs.writeShellApplication {
          name = "login";
          runtimeInputs = [ pkgs.firefox ];
          text = ''
            [ "$#" -eq 0 ] || { [ "$#" -eq 2 ] && [ "$1" = --data-dir ]; } || { echo "usage: login [--data-dir DIR]" >&2; exit 2; }
            profile="''${2:-$PWD}/.deviantart-login"
            unset LD_LIBRARY_PATH  # see playwrightEnv
            mkdir -p "$profile"
            echo "Opening Firefox — sign in to DeviantArt, then close the window."
            echo "(If the page never loads, allow firefox through opensnitch.)"
            firefox --no-remote --profile "$profile" https://www.deviantart.com/users/login
          '';
        }}/bin/login";
      };
      # Developer tools run from the checkout: `nix develop -c NAME`. Not shipped as apps.
      devTool = name: text: pkgs.writeShellScriptBin name ''
        cd "$(${pkgs.git}/bin/git rev-parse --show-toplevel)"
        ${text}
      '';
    in {
      checks.${system}.package-smoke = packageSmoke;
      packages.${system} = {
        inherit jscpd;
        publicator-core = rustCli;
        publicator-desktop = rustDesktop;
      };
      apps.${system} = {
        # `ui` is the native Iced frontend; browser publishing remains a CLI worker.
        ui = {
          type = "app";
          program = pkgs.lib.getExe rustDesktop;
        };
        # Publish one pending entry by default, one by UUID, or all pending entries.
        da-publish = rustCommand "da-publish";
        generate-meta = rustCommand "generate-meta";
        vision-models = rustCommand "vision-models";
        validate = rustCommand "validate";
        echo-first = rustCommand "echo-first";
        prompt-audit = rustCommand "prompt-audit";
        login = login;
      };
      devShells.${system}.default = pkgs.mkShell {
        packages = [
          (devTool "ui-sandbox" ''exec bash scripts/ui-sandbox.sh "$@"'')
          # The full gate.
          (devTool "quality" ''exec bash scripts/quality.sh "$@"'')
          # Unattended native-window replay of the acceptance stories on a private Xvfb display
          # (fake services only); scripts/native-ui-smoke.sh stays the supervised human tool.
          (devTool "native-acceptance" ''exec python3 scripts/native-ui-replay.py "$@"'')
          # Mutation testing of the Rust changed since master (docs/README.md).
          (devTool "mutate" ''BASE=master exec bash scripts/mutate.sh "$@"'')
          # The checkout's worker steps match the static skill.
          (devTool "check-steps" ''
            exec python/publicator-da-worker --check-steps \
              --skill .claude/skills/publish-deviantart/SKILL.md
          '')
          # Python-only DOM prober; not part of the publication pipeline. Stays in the caller's
          # directory: that is its default for `.deviantart-session/`.
          (pkgs.writeShellScriptBin "pw-daemon" ''
            export PYTHONPATH=${runtimeAssets}/python
            ${playwrightEnv}
            exec ${python}/bin/python -m publicator_da.pw_daemon "$@"
          '')
          devPython pkgs.git pkgs.imagemagick pkgs.playwright-driver.browsers
          pkgs.ollama pkgs.llmfit pkgs.rustc pkgs.cargo pkgs.rustfmt pkgs.clippy
          pkgs.rust-code-analysis jscpd cargoMutants
          pkgs.pkg-config pkgs.openssl pkgs.pcre2 pkgs.jq pkgs.curl pkgs.xvfb pkgs.xvfb-run pkgs.x11vnc
          pkgs.novnc pkgs.python312Packages.websockify pkgs.xdotool pkgs.xwininfo
          pkgs.xprop pkgs.xdpyinfo pkgs.wmctrl pkgs.openbox pkgs.nodejs pkgs.playwright-test
        ];
        shellHook = ''
          ${playwrightEnv}
          export NOVNC_WEB=${pkgs.novnc}/share/webapps/novnc
          # Only pinned libraries: a host path silently skipped the Firefox DOM tests.
          export LD_LIBRARY_PATH=${pkgs.lib.makeLibraryPath desktopRuntime}
        '';
      };
    };
}
