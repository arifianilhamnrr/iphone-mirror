APP_NAME := iPhone Mirror.app
APP := dist/$(APP_NAME)
HELPER := $(APP)/Contents/Helpers/iPhone Mirror Stream.app
# Optional cross-compile: set RUST_TARGET (e.g. x86_64-apple-darwin) and a
# matching ARCH to build the x86_64 release on an Apple Silicon CI runner.
# Both default to the host, so a plain `make` behaves exactly as before.
RUST_TARGET ?=
CARGO_TARGET_FLAG := $(if $(RUST_TARGET),--target $(RUST_TARGET),)
TARGET := target/$(if $(RUST_TARGET),$(RUST_TARGET)/,)release/iphone-mirror
LAUNCHER := build/iphone-mirror-launcher
ICON := resources/AppIcon.icns
VERSION := $(shell /usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' Info.plist)
BUILD := $(shell /usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' Info.plist)
ARCH ?= $(shell uname -m)
MACOSX_DEPLOYMENT_TARGET := 12.0
export MACOSX_DEPLOYMENT_TARGET
SIGN_IDENTITY ?= $(shell security find-identity -v -p codesigning 2>/dev/null | awk -F'"' '/Apple Development/ {print $$2; exit}')
EFFECTIVE_SIGN := $(if $(strip $(SIGN_IDENTITY)),$(SIGN_IDENTITY),-)
ZIP := dist/iPhone-Mirror-v$(VERSION)-macOS-$(ARCH).zip
DMG := dist/iPhone-Mirror-v$(VERSION)-macOS-$(ARCH).dmg
DMG_ROOT := build/dmg-root

.PHONY: all build bump-build reset-build icon bundle package installer checksums verify clean

all: build

bump-build:
	@next=$$(($$( /usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' Info.plist ) + 1)); \
	/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $$next" Info.plist; \
	echo "Bumped CFBundleVersion to $$next"

reset-build:
	@/usr/libexec/PlistBuddy -c "Set :CFBundleVersion 1" Info.plist
	@echo "Reset CFBundleVersion to 1"

build:
	cargo build --release --locked $(CARGO_TARGET_FLAG)
	mkdir -p build/swift-cache
	xcrun swiftc -O -parse-as-library -module-cache-path build/swift-cache -target $(ARCH)-apple-macosx$(MACOSX_DEPLOYMENT_TARGET) launcher/*.swift -framework AppKit -framework SwiftUI -framework Network -framework UserNotifications -framework CoreBluetooth -o "$(LAUNCHER)"

icon:
	python3 scripts/generate_icon.py

bundle: build
	@echo "Bundling $(APP)..."
	# Keep the built .app in dist/ from being indexed by Spotlight/LaunchServices;
	# otherwise Launchpad shows a duplicate next to the installed /Applications copy.
	@mkdir -p dist
	@touch dist/.metadata_never_index
	rm -rf "$(APP)"
	mkdir -p "$(APP)/Contents/MacOS" "$(APP)/Contents/Resources" "$(HELPER)/Contents/MacOS" "$(HELPER)/Contents/Resources"
	cp Info.plist "$(APP)/Contents/Info.plist"
	cp "$(ICON)" "$(APP)/Contents/Resources/AppIcon.icns"
	cp "$(ICON)" "$(HELPER)/Contents/Resources/AppIcon.icns"
	cp "$(LAUNCHER)" "$(APP)/Contents/MacOS/iphone-mirror-launcher"
	cp "$(TARGET)" "$(HELPER)/Contents/MacOS/iphone-mirror-backend"
	python3 -c 'import plistlib; plistlib.dump({"CFBundleExecutable":"iphone-mirror-backend","CFBundleIdentifier":"id.web.projectar.iphone-mirror.stream","CFBundleName":"iPhone Mirror Stream","CFBundlePackageType":"APPL","CFBundleShortVersionString":"$(VERSION)","CFBundleVersion":"$(BUILD)","CFBundleIconFile":"AppIcon","LSMinimumSystemVersion":"12.0","LSUIElement":False,"NSHighResolutionCapable":True,"NSLocalNetworkUsageDescription":"iPhone Mirror connects to your iPhone over Wi-Fi for screen mirroring and input control.","NSBonjourServices":["_remotepairing._tcp","_apple-mobdev2._tcp","_airplay._tcp","_raop._tcp"]}, open("$(HELPER)/Contents/Info.plist", "wb"))'
	chmod +x "$(APP)/Contents/MacOS/iphone-mirror-launcher" "$(HELPER)/Contents/MacOS/iphone-mirror-backend"
	plutil -lint "$(APP)/Contents/Info.plist"
	plutil -lint "$(HELPER)/Contents/Info.plist"
	codesign --force --sign "$(EFFECTIVE_SIGN)" "$(HELPER)"
	codesign --force --deep --sign "$(EFFECTIVE_SIGN)" "$(APP)"
	@echo "Build complete: $(APP) (signed with: $(EFFECTIVE_SIGN))"

verify: bundle
	codesign --verify --deep --strict --verbose=2 "$(APP)"
	@test "$$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$(APP)/Contents/Info.plist")" = "iphone-mirror-launcher"
	@test -x "$(APP)/Contents/MacOS/iphone-mirror-launcher"
	@test -x "$(HELPER)/Contents/MacOS/iphone-mirror-backend"
	@test "$$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$(HELPER)/Contents/Info.plist")" = "id.web.projectar.iphone-mirror.stream"

package-linux:
	cargo build --release --locked
	bash scripts/package-linux.sh

package: verify installer
	rm -f "$(ZIP)"
	ditto -c -k --sequesterRsrc --keepParent "$(APP)" "$(ZIP)"
	$(MAKE) checksums
	# Remove the loose .app after packaging: a second copy with the same bundle
	# ID in dist/ makes Launchpad show a duplicate of the installed app.
	rm -rf "$(APP)"
	@echo "Packages complete: $(ZIP) and $(DMG)"

installer: verify
	rm -rf "$(DMG_ROOT)" "$(DMG)"
	mkdir -p "$(DMG_ROOT)"
	cp -R "$(APP)" "$(DMG_ROOT)/$(APP_NAME)"
	ln -s /Applications "$(DMG_ROOT)/Applications"
	hdiutil create -volname "iPhone Mirror $(VERSION)" -srcfolder "$(DMG_ROOT)" -ov -format UDZO "$(DMG)"
	rm -rf "$(DMG_ROOT)"

checksums:
	cd dist && shasum -a 256 "$$(basename "$(ZIP)")" "$$(basename "$(DMG)")" > SHA256SUMS.txt

clean:
	cargo clean
	rm -rf dist build
