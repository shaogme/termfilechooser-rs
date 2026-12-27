PREFIX ?= /usr/local
DESTDIR ?=
INSTALL ?= install
CARGO_TARGET_DIR ?= target

PORTAL_DIR = $(DESTDIR)$(PREFIX)/share/xdg-desktop-portal/portals
DBUS_SERVICE_DIR = $(DESTDIR)$(PREFIX)/share/dbus-1/services
BIN_DIR = $(DESTDIR)$(PREFIX)/bin
MAN1_DIR = $(DESTDIR)$(PREFIX)/share/man/man1
MAN7_DIR = $(DESTDIR)$(PREFIX)/share/man/man7
DOC_DIR = $(DESTDIR)$(PREFIX)/share/doc/termfilechooser-rs

.PHONY: all install release-package verify check-deployment check-deployment-vm check-manager-vm acceptance clean

all:
	cargo build --workspace --release

install: all
	$(INSTALL) -Dm755 "$(CARGO_TARGET_DIR)/release/termfilechooser-daemon" "$(BIN_DIR)/termfilechooser-daemon"
	$(INSTALL) -Dm755 "$(CARGO_TARGET_DIR)/release/termfilechooser-ui" "$(BIN_DIR)/termfilechooser-ui"
	$(INSTALL) -Dm644 data/termfilechooser-rs.portal "$(PORTAL_DIR)/termfilechooser-rs.portal"
	$(INSTALL) -Dm644 data/config.toml.example "$(DESTDIR)$(PREFIX)/share/termfilechooser-rs/config.toml.example"
	$(INSTALL) -Dm644 data/portals.conf.example "$(DESTDIR)$(PREFIX)/share/termfilechooser-rs/portals.conf.example"
	$(INSTALL) -Dm644 man/termfilechooser-daemon.1 "$(MAN1_DIR)/termfilechooser-daemon.1"
	$(INSTALL) -Dm644 man/termfilechooser-rs.7 "$(MAN7_DIR)/termfilechooser-rs.7"
	$(INSTALL) -Dm644 README.md "$(DOC_DIR)/README.md"
	$(INSTALL) -Dm644 LICENSE "$(DOC_DIR)/LICENSE"
	$(INSTALL) -Dm644 docs/config.md "$(DOC_DIR)/config.md"
	$(INSTALL) -Dm644 docs/design.md "$(DOC_DIR)/design.md"
	$(INSTALL) -Dm644 docs/logging.md "$(DOC_DIR)/logging.md"
	$(INSTALL) -Dm644 docs/support.md "$(DOC_DIR)/support.md"
	$(INSTALL) -Dm644 docs/tests.md "$(DOC_DIR)/tests.md"
	mkdir -p "$(DBUS_SERVICE_DIR)"
	sed 's|@PREFIX@|$(PREFIX)|g' data/org.freedesktop.impl.portal.desktop.termfilechooser_rs.service.in > "$(DBUS_SERVICE_DIR)/org.freedesktop.impl.portal.desktop.termfilechooser_rs.service"

release-package: all
	./scripts/build-release-package.sh "$(CARGO_TARGET_DIR)"

verify:
	cargo fmt --all -- --check
	cargo clippy --all-targets --all-features --workspace -- -D warnings
	cargo test --workspace --all-targets --all-features
	cargo cop --all-targets --all-features --workspace

check-deployment:
	./scripts/check-deployment.sh

check-deployment-vm:
	./scripts/check-deployment-vm.sh

check-manager-vm:
	./scripts/check-manager-vm.sh

acceptance:
	./scripts/acceptance.sh

clean:
	cargo clean
