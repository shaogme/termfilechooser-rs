let
  sources = import ../npins;
  pkgs = import sources.nixpkgs { config.allowUnfree = true; };
  package = pkgs.callPackage ./package.nix { };
  # ranger's setup.py publishes the Python distribution as ranger-fm while
  # nixpkgs uses ranger as the CLI package name. Keep the upstream package and
  # runtime intact, but use its distribution name for nixpkgs' metadata check
  # in this VM-only test derivation.
  rangerPackage = pkgs.ranger.overridePythonAttrs (_: {
    pname = "ranger-fm";
  });
  nixpkgsRevision = "cdaea047fcab9e534ffff5011e32872ec500665d";
  portalClientProbe = pkgs.stdenv.mkDerivation {
    pname = "termfilechooser-rs-manager-portal-client-probe";
    version = "1";
    src = ../scripts/portal-client-probe.c;
    dontUnpack = true;
    nativeBuildInputs = [ pkgs.pkg-config ];
    buildInputs = [ pkgs.glib ];
    buildPhase = ''
      $CC $src $(pkg-config --cflags --libs gio-2.0) -o portal-client-probe
    '';
    installPhase = ''
      install -Dm755 portal-client-probe $out/bin/portal-client-probe
    '';
  };
  nativeConverter = pkgs.writeText "termfilechooser-manager-vm-native-to-nul.py" (
    builtins.readFile ../scripts/manager-vm/native-to-nul.py
  );
  makeManagerWrapper = { name, source, executable }:
    pkgs.writeShellScriptBin name ''
      export TFC_VM_MANAGER_BIN="''${TFC_VM_MANAGER_BIN:-${executable}}"
      export TFC_VM_CONVERTER=${pkgs.lib.escapeShellArg "${nativeConverter}"}
      export TFC_VM_PYTHON_BIN=${pkgs.lib.escapeShellArg "${pkgs.python3}/bin/python3"}
      ${builtins.readFile source}
    '';
  yaziWrapper = makeManagerWrapper {
    name = "termfilechooser-yazi-nul-paths-v1";
    source = ../scripts/manager-vm/yazi-nul-paths-v1.sh;
    executable = "${pkgs.yazi}/bin/yazi";
  };
  rangerWrapper = makeManagerWrapper {
    name = "termfilechooser-ranger-nul-paths-v1";
    source = ../scripts/manager-vm/ranger-nul-paths-v1.sh;
    executable = "${rangerPackage}/bin/ranger";
  };
  terminalPty = pkgs.writeShellScriptBin "termfilechooser-manager-vm-terminal" ''
    export TFC_VM_EXPECT_BIN=${pkgs.lib.escapeShellArg "${pkgs.expect}/bin/expect"}
    export TFC_VM_EXPECT_SCRIPT=${pkgs.lib.escapeShellArg "${../scripts/manager-vm/terminal-pty.exp}"}
    ${builtins.readFile ../scripts/manager-vm/terminal-pty.sh}
  '';
  wrapperTest = pkgs.writeShellScriptBin "termfilechooser-manager-vm-wrapper-test" ''
    export TFC_VM_CONVERTER=${pkgs.lib.escapeShellArg "${nativeConverter}"}
    export TFC_VM_YAZI_WRAPPER=${pkgs.lib.escapeShellArg "${yaziWrapper}/bin/termfilechooser-yazi-nul-paths-v1"}
    export TFC_VM_RANGER_WRAPPER=${pkgs.lib.escapeShellArg "${rangerWrapper}/bin/termfilechooser-ranger-nul-paths-v1"}
    export TFC_VM_BASH_BIN=${pkgs.lib.escapeShellArg "${pkgs.bash}/bin/bash"}
    export TFC_VM_PYTHON_BIN=${pkgs.lib.escapeShellArg "${pkgs.python3}/bin/python3"}
    ${builtins.readFile ../scripts/manager-vm/test-wrappers.sh}
  '';
  managerProbe = pkgs.writeShellScriptBin "termfilechooser-manager-vm-portal-probe" ''
    export TFC_VM_PORTAL_CLIENT_PROBE=${pkgs.lib.escapeShellArg "${portalClientProbe}/bin/portal-client-probe"}
    export TFC_VM_WRAPPER_TEST=${pkgs.lib.escapeShellArg "${wrapperTest}/bin/termfilechooser-manager-vm-wrapper-test"}
    export TFC_VM_TERMINAL_PTY=${pkgs.lib.escapeShellArg "${terminalPty}/bin/termfilechooser-manager-vm-terminal"}
    export TFC_VM_YAZI_WRAPPER=${pkgs.lib.escapeShellArg "${yaziWrapper}/bin/termfilechooser-yazi-nul-paths-v1"}
    export TFC_VM_RANGER_WRAPPER=${pkgs.lib.escapeShellArg "${rangerWrapper}/bin/termfilechooser-ranger-nul-paths-v1"}
    export TFC_VM_YAZI_BIN=${pkgs.lib.escapeShellArg "${pkgs.yazi}/bin/yazi"}
    export TFC_VM_RANGER_BIN=${pkgs.lib.escapeShellArg "${rangerPackage}/bin/ranger"}
    export TFC_VM_CONVERTER=${pkgs.lib.escapeShellArg "${nativeConverter}"}
    export TFC_VM_PYTHON_BIN=${pkgs.lib.escapeShellArg "${pkgs.python3}/bin/python3"}
    export TFC_VM_NIXPKGS_REVISION=${pkgs.lib.escapeShellArg nixpkgsRevision}
    export TFC_VM_YAZI_PACKAGE_VERSION=${pkgs.lib.escapeShellArg pkgs.yazi.version}
    export TFC_VM_RANGER_PACKAGE_VERSION=${pkgs.lib.escapeShellArg rangerPackage.version}
    exec ${pkgs.bash}/bin/bash ${../scripts/manager-vm/portal-probe.sh} "$@"
  '';
in
pkgs.testers.runNixOSTest {
  name = "termfilechooser-rs-manager-integration";

  nodes.machine = { ... }: {
    services.dbus.enable = true;
    users.users.portal-test = {
      isNormalUser = true;
      uid = 1200;
      home = "/home/portal-test";
      createHome = true;
    };
    environment.systemPackages = [
      package
      portalClientProbe
      pkgs.dbus
      pkgs.expect
      pkgs.glib
      rangerPackage
      pkgs.yazi
      rangerWrapper
      terminalPty
      wrapperTest
      yaziWrapper
    ];
    xdg.portal = {
      enable = true;
      extraPortals = [ package ];
      config.common = {
        default = "none";
        "org.freedesktop.impl.portal.FileChooser" = "termfilechooser-rs";
      };
    };
  };

  testScript = ''
    machine.start()
    machine.wait_for_unit("multi-user.target")
    machine.succeed("${package}/bin/termfilechooser-daemon --check-config ${package}/share/termfilechooser-rs/config.toml.example")
    machine.succeed("install -d -m 0700 -o portal-test -g users /run/user/1200")
    machine.succeed("su - portal-test -c 'XDG_RUNTIME_DIR=/run/user/1200 XDG_CURRENT_DESKTOP=manager-vm XDG_DATA_DIRS=/run/current-system/sw/share ${managerProbe}/bin/termfilechooser-manager-vm-portal-probe org.freedesktop.impl.portal.desktop.termfilechooser_rs'")
  '';
}
