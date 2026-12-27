let
  sources = import ../npins;
  pkgs = import sources.nixpkgs { config.allowUnfree = true; };
  package = pkgs.callPackage ./package.nix { };
  chooserProbe = pkgs.writeShellScript "termfilechooser-rs-terminal-chooser-probe" (
    builtins.readFile ../scripts/terminal-manager-vm-probe.sh
  );
  portalClientProbe = pkgs.stdenv.mkDerivation {
    pname = "termfilechooser-rs-portal-client-probe";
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
in
pkgs.testers.runNixOSTest {
  name = "termfilechooser-rs-deployment";

  nodes.machine = { pkgs, ... }:
    let
    in
    {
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
        pkgs.glib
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
    machine.succeed("test -s ${package}/share/man/man1/termfilechooser-daemon.1.gz")
    machine.succeed("test -s ${package}/share/doc/termfilechooser-rs/support.md")
    machine.succeed("test -s ${package}/share/doc/termfilechooser-rs/logging.md")
    machine.succeed("su - portal-test -c 'TFC_VM_PORTAL_CLIENT_PROBE=${portalClientProbe}/bin/portal-client-probe XDG_RUNTIME_DIR=/run/user/1200 XDG_CURRENT_DESKTOP=acceptance XDG_DATA_DIRS=/run/current-system/sw/share ${chooserProbe} org.freedesktop.impl.portal.desktop.termfilechooser_rs'")
  '';
}
