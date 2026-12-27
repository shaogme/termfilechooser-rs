{ lib, rustPlatform }:

rustPlatform.buildRustPackage {
  pname = "termfilechooser-rs";
  version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;
  src = ../.;
  cargoLock.lockFile = ../Cargo.lock;

  postInstall = ''
    install -Dm644 ${../data/termfilechooser-rs.portal} \
      $out/share/xdg-desktop-portal/portals/termfilechooser-rs.portal
    install -Dm644 ${../data/config.toml.example} \
      $out/share/termfilechooser-rs/config.toml.example
    install -Dm644 ${../data/portals.conf.example} \
      $out/share/termfilechooser-rs/portals.conf.example
    install -Dm644 ${../man/termfilechooser-daemon.1} \
      $out/share/man/man1/termfilechooser-daemon.1
    install -Dm644 ${../man/termfilechooser-rs.7} \
      $out/share/man/man7/termfilechooser-rs.7
    install -Dm644 ${../LICENSE} $out/share/doc/termfilechooser-rs/LICENSE
    install -Dm644 ${../docs/config.md} $out/share/doc/termfilechooser-rs/config.md
    install -Dm644 ${../docs/design.md} $out/share/doc/termfilechooser-rs/design.md
    install -Dm644 ${../docs/logging.md} $out/share/doc/termfilechooser-rs/logging.md
    install -Dm644 ${../docs/support.md} $out/share/doc/termfilechooser-rs/support.md
    install -Dm644 ${../docs/tests.md} $out/share/doc/termfilechooser-rs/tests.md
    mkdir -p $out/share/dbus-1/services
    substitute ${../data/org.freedesktop.impl.portal.desktop.termfilechooser_rs.service.in} \
      $out/share/dbus-1/services/org.freedesktop.impl.portal.desktop.termfilechooser_rs.service \
      --replace-fail '@PREFIX@' "$out"
  '';

  meta = {
    description = "Terminal-driven XDG Desktop Portal FileChooser backend";
    license = lib.licenses.unfree;
    platforms = lib.platforms.linux;
    mainProgram = "termfilechooser-daemon";
  };
}
