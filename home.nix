{ config, pkgs, ... }:

let
  t3codeOptions = {
    enableClaude = true;
    enableGitHub = true;
    enableGitLab = true;
    enableCodex = false;
  };
  # T3's preview browser is a generic Linux Chrome that it downloads into
  # ~/.t3/tools. `t3 browser setup` would install its libraries with apt-get,
  # which NixOS lacks, so the `t3` wrapper hands them to nix-ld instead. Only
  # T3 and what it starts see them; the desktop app is not affected.
  t3BrowserLibs = with pkgs; [
    glib nspr nss atk at-spi2-atk at-spi2-core dbus expat libgbm alsa-lib
    libxkbcommon systemd
    libx11 libxcomposite libxdamage libxext libxfixes libxrandr libxcb
  ];
  t3code = (pkgs.t3code.override t3codeOptions).overrideAttrs (old: {
    # Pairings last 60 days instead of the hardcoded 30; there is no setting.
    # The server is a prebuilt binary, so edit its embedded JS in place (same
    # length). The build fails if a new release no longer matches.
    postInstall = (old.postInstall or "") + ''
      server=$out/libexec/t3code/t3
      if [ "$(grep -ac 'DEFAULT_SESSION_TTL = days(30);' "$server")" != 1 ]; then
        echo "t3code: the session lifetime patch in home.nix no longer matches" >&2
        exit 1
      fi
      sed -i 's/DEFAULT_SESSION_TTL = days(30);/DEFAULT_SESSION_TTL = days(60);/' "$server"
    '';
    # --set-default first: setting the variable at all replaces nix-ld's own
    # default directory, so keep that one when nothing else has set it.
    postFixup = (old.postFixup or "") + ''
      wrapProgram $out/bin/t3 \
        --set-default NIX_LD_LIBRARY_PATH /run/current-system/sw/share/nix-ld/lib \
        --suffix NIX_LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath t3BrowserLibs}
    '';
  });
  t3Pair = pkgs.callPackage ./pkgs/t3-pair/package.nix { inherit t3code; };
  llmToolkit = pkgs.callPackage ./pkgs/llm-toolkit/package.nix { };
  wisprFlow = pkgs.callPackage ./pkgs/wispr-flow/package.nix { };
in

{
    # home.username / home.homeDirectory are set by the home-manager NixOS
    # module from users.users.<name> (configuration.nix).

    home.packages = [
      # `llm`: CLI + TUI of the llm-toolkit daemon (service: systemd.user.services.llm-toolkit
      # below). `llm tui` shows the e-INFRA request queue and the OCR queue; `llm ocr ...` is
      # what OpenCode's ocr_image/ocr_pdf tools call; `local-ocr` is the old name for it.
      llmToolkit

      # Wispr Flow dictation (pkgs/wispr-flow, pinned AppImage).
      wisprFlow

      pkgs.vlc
      pkgs.digikam
      pkgs.discord
      pkgs.gimp pkgs.imagemagick
      pkgs.inkscape
      pkgs.blender

      pkgs.vmtouch

      pkgs.prusa-slicer

      pkgs.claude-code
      pkgs.claude-desktop
      pkgs.aider-chat
      # T3 Code (t3.codes) desktop GUI for coding agents, from the t3code flake
      # overlay (see flake.nix; nixpkgs' t3code is old and needs an EOL Electron).
      # The launcher bundles claude, gh and glab on its PATH; sign in with `claude`,
      # `gh auth login` and `glab auth login`. Codex is on upstream by default; we don't use it.
      (pkgs.t3code-desktop.override t3codeOptions)
      # The headless CLI shares the desktop's release and provider tools. The
      # manual-start-only service below uses it without launching Electron.
      t3code
      t3Pair
      # T3 Code's device hub lazily runs `npm install agent-device@<ver>` into
      # ~/.t3/tools/agent-device; without npm on PATH that spawn fails (NotFound)
      # and the Device panel reports "device hub not installed".
      pkgs.nodejs
      # Herdr (herdr.dev) agent runtime; provided by the herdr flake's overlay
      # (see flake.nix) and built from source there.
      pkgs.herdr
      # Bare interpreter only (no libraries): coding agents and one-off scripts
      # assume `python3` exists. Project dependencies still belong in the
      # project dev shell, whose python shadows this one.
      pkgs.python3
      pkgs.jq
      pkgs.libnotify

      # CLI productivity: fast search (ripgrep/fd), structural
      # search-and-rewrite (ast-grep), command benchmarking (hyperfine).
      # delta is wired below via programs.delta, not listed here.
      pkgs.ripgrep
      pkgs.fd
      pkgs.ast-grep
      pkgs.hyperfine

      # Debugging/inspection tools for coding agents (and you): none of these
      # were on PATH, so agents had to improvise with node/python one-offs.
      pkgs.sqlite # inspect ~/.t3/userdata/state.sqlite and other app DBs
      pkgs.websocat # poke WebSocket/CDP endpoints (Electron --remote-debugging-port)
      pkgs.lsof # who holds a port/file (e.g. a lock on ~/.t3)
      pkgs.file
      pkgs.tree
      pkgs.bind # dig/nslookup
      pkgs.wget
      pkgs.bat
      pkgs.fzf
      pkgs.tmux
      pkgs.poppler-utils # pdftotext/pdftoppm
      pkgs.ffmpeg-headless
      pkgs.xdotool # drive XWayland/X11 windows (Electron apps run under X11 here)
      # Nix/NixOS workflow: diff closures after a rebuild, browse what pulls in
      # what, lint shell, format and language-serve .nix files.
      pkgs.nvd
      pkgs.nix-tree
      pkgs.nix-diff # why two derivations differ (nvd only shows versions)
      pkgs.shellcheck
      pkgs.nixfmt
      pkgs.statix # lints Nix anti-patterns
      pkgs.deadnix # finds unused bindings/arguments
      pkgs.nil # LSP; Claude Code uses it via claude-plugins/ (nil-lsp)
      pkgs.nixd # evaluating LSP (option completion) for editors

      # gh copies one-time login codes with the first of these it finds.
      pkgs.wl-clipboard # Wayland: wl-copy / wl-paste
      pkgs.xclip # X11 and XWayland apps

      pkgs.chromium

      pkgs.unityhub
      pkgs.figma-linux
      pkgs.vue

      # Zotero 11 beta: Firefox ESR 153 runtime (Zotero 10 bundles the EOL
      # ESR 140). See pkgs/zotero-beta/package.nix.
      (pkgs.callPackage ./pkgs/zotero-beta/package.nix { })
      pkgs.obsidian

      pkgs.libreoffice-qt
      pkgs.onlyoffice-desktopeditors
      pkgs.hunspell
      pkgs.hunspellDicts.cs_CZ
      pkgs.hunspellDicts.uk_UA

      pkgs.arduino
      pkgs.freecad
      pkgs.net-tools

      pkgs.rpi-imager # Raspberry Pi Imager, for writing SD cards

      # Bootable USB writers (Rufus is Windows-only). Impression: GNOME app
      # for Linux/hybrid ISOs (dd-style). WoeUSB-ng: Windows installer ISOs,
      # which can't simply be dd'd (needs NTFS/UEFI:NTFS split) - `woeusbgui`
      # or `sudo woeusb --device win.iso /dev/sdX`. Ventoy is left out:
      # nixpkgs marks it insecure (prebuilt binary blobs).
      pkgs.impression
      pkgs.woeusb-ng

      # opencode's bundled native file-watcher addon dlopen()s libstdc++.so.6
      # at runtime, which isn't on the default search path under Nix (no FHS).
      # Wrap just this binary with LD_LIBRARY_PATH rather than setting it
      # system-wide, to avoid shadowing other packages' own libstdc++.
      # OPENCODE_CONFIG adds the MCP servers from apps/mcp.nix on top of the
      # hand-kept ~/.config/opencode/opencode.json (opencode merges the two).
      (pkgs.symlinkJoin {
        name = "opencode";
        paths = [ pkgs.opencode ];
        buildInputs = [ pkgs.makeWrapper ];
        postBuild = ''
          wrapProgram $out/bin/opencode \
            --suffix LD_LIBRARY_PATH : ${pkgs.stdenv.cc.cc.lib}/lib \
            --set-default OPENCODE_CONFIG ${config.xdg.configHome}/opencode/mcp.json
        '';
      })
    ];

    # OpenCode auto-discovers this global plugin. Pin the executable to the
    # same Nix package instead of relying on PATH in GUI/agent environments.
    # (Renamed from local-ocr.js; Home Manager drops the old link.)
    home.file.".config/opencode/plugins/llm-toolkit-ocr.js".text =
      builtins.replaceStrings [ "__LLM__" ] [ "${llmToolkit}/bin/llm" ]
        (builtins.readFile ./pkgs/llm-toolkit/opencode-plugin.js);

    # ~/.local/bin is already on PATH and, unlike /etc/profiles, is refreshed by
    # standalone Home Manager activation too. Keep the manual CLIs in step.
    home.file.".local/bin/llm".source = "${llmToolkit}/bin/llm";
    home.file.".local/bin/local-ocr".source = "${llmToolkit}/bin/local-ocr";

    programs.git = {
      package = pkgs.gitFull;
      enable = true;
      lfs.enable = true;
      settings = {
        user.name = "Martin Kocich";
        user.email = "kocichmartin@gmail.com";
        init.defaultBranch = "main";
      };
    };

    programs.delta = {
      enable = true;
      enableGitIntegration = true;
    };

    programs.lazygit.enable = true;

    programs.direnv.enable = true;
    programs.vscode = {
      enable = true;
    };

    # kitty: claude-notifications-go has full tab-level click-to-focus support
    # for it (unlike GNOME Console, which is window-level only). Remote
    # control (scoped to a per-instance socket, not exposed to other apps)
    # lets it jump straight to the exact tab, via $KITTY_LISTEN_ON.
    programs.kitty.enable = true;
    programs.kitty.settings = {
      allow_remote_control = "socket-only";
    # No enableSshSupport: SSH keys come from GNOME's gcr-ssh-agent (passphrases
    # in the login keyring). With it on, home-manager's set-SSH_AUTH_SOCK
    # service races gcr's own `set-environment` and can leave apps (T3 Code's
    # `ssh localhost`, BatchMode) pointing at this agent, which holds no keys:
    # the key file is encrypted, so ssh fails and T3 asks for a passphrase.
      listen_on = "unix:/tmp/kitty-{kitty_pid}";
    };

    services.gpg-agent = {
      enable = true;
      defaultCacheTtl = 1800;
    };

    # Starts at boot (users.users.<name>.linger in configuration.nix keeps the
    # user manager running without a login); `serve` never opens a browser or
    # GUI. The desktop app shares ~/.t3 with this server: if its own local
    # server was started first, exit 78 means another server already owns it,
    # so use the desktop's Local environment off / connect it to this server
    # (`t3-pair desktop`). If the app only shows "This T3 home is unavailable",
    # the option got switched back on: set "localEnvironmentEnabled": false in
    # ~/.t3/userdata/desktop-settings.json.
    systemd.user.services.t3code = {
      Unit.Description = "T3 Code headless server";
      Install.WantedBy = [ "default.target" ];
      Service = {
        ExecStart = "${pkgs.lib.getExe t3code} serve --host 0.0.0.0 --port 3773";
        # Match the desktop server: the firewall exposes port 3773 only over
        # Tailscale, not the LAN or ZeroTier (see system/firewall.nix).
        Environment = "PATH=${config.home.path}/bin:/run/current-system/sw/bin";
        Restart = "on-failure";
        RestartPreventExitStatus = 78;
        RestartSec = 5;
      };
    };
    
    # The llm-toolkit daemon: one idle-cheap process (a few MB, no wakeups) hosting
    #  - proxy: queues opencode's requests to llm.ai.e-infra.cz so they stay under
    #    the key's max_parallel_requests limit (4) instead of being rejected, which
    #    left T3 Code threads stuck "running". opencode.json points
    #    provider.llm.options.baseURL at 127.0.0.1:4141, as it did for the old
    #    einfra-gate. Status: curl 127.0.0.1:4141/_gate/status
    #  - ocr: a one-job-at-a-time queue in front of PaddleOCR-VL (llama.cpp, GPU with
    #    CPU fallback), started on demand and unloaded after LLM_OCR_IDLE_SECS idle.
    # Watch both with `llm tui`. Docs and settings: docs/LLM-TOOLKIT.md.
    # Restarting it cuts any generation in progress.
    systemd.user.services.llm-toolkit = {
      Unit = {
        Description = "LLM toolkit (e-INFRA request queue + on-demand OCR)";
        Before = [ "t3code.service" ];
      };
      Install.WantedBy = [ "default.target" ];
      Service = {
        ExecStart = "${pkgs.lib.getExe llmToolkit} daemon";
        Environment = [
          "LLM_MODULES=proxy,ocr"
          "LLM_PROXY_HOST=127.0.0.1"
          "LLM_PROXY_PORT=4141"
          "LLM_PROXY_UPSTREAM=https://llm.ai.e-infra.cz"
          "LLM_PROXY_SLOTS=4"
          # The CUDA llama.cpp from apps/llm.nix. Through the system profile, so
          # a rebuild updates it without touching this unit.
          "LLM_OCR_LLAMA_SERVER=/run/current-system/sw/bin/llama-server"
          "LLM_OCR_CONCURRENCY=1"
          "LLM_OCR_IDLE_SECS=90"
        ];
        Restart = "on-failure";
        RestartSec = 2;
        NoNewPrivileges = true;
        PrivateTmp = true;
        # The OCR engine (a child process) is the only big thing here: ~0.7 GiB
        # on the GPU path, ~2.5 GiB on the CPU path. A runaway ends at the cap.
        MemoryHigh = "4G";
        MemoryMax = "6G";
      };
    };

    # Pairings expire; offer a new one a week ahead (pkgs/t3-pair).
    systemd.user.services.t3-pair-check = {
      Unit.Description = "Warn before T3 Code pairings expire";
      Service.ExecStart = "${pkgs.lib.getExe t3Pair} check";
    };
    systemd.user.timers.t3-pair-check = {
      Unit = {
        Description = "Daily T3 Code pairing expiry check";
        PartOf = [ "graphical-session.target" ];
      };
      Timer = {
        OnActiveSec = "2min";
        OnCalendar = "daily";
      };
      Install.WantedBy = [ "graphical-session.target" ];
    };

    programs.firefox.enable = true;
    # Keep the pre-26.05 profile location; the existing profile lives here.
    programs.firefox.configPath = ".mozilla/firefox";

    # Let Home Manager install and manage itself.
    programs.home-manager.enable = true;

    # The state version is required and should stay at the version you
    # originally installed.
    home.stateVersion = "25.05";
}
