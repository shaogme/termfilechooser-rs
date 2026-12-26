let
  sources = import ../npins;
  pkgs = import sources.nixpkgs { config.allowUnfree = true; };
in
pkgs.mkShell {
  packages = [ pkgs.cargo pkgs.clippy pkgs.dbus pkgs.glib pkgs.gnumake pkgs.npins pkgs.python3 pkgs.ripgrep pkgs.rustc pkgs.rustfmt ];

  shellHook = ''
    export TERMFILECHOOSER_DBUS_SESSION_CONFIG="${pkgs.dbus}/share/dbus-1/session.conf"
  '';
}
