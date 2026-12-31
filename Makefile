APP_NAME    := aissistant
APPIMAGE    := target/release/bundle/appimage/$(APP_NAME)_0.1.0_amd64.AppImage
INSTALL_DIR := $(HOME)/Applications
DESKTOP_DIR := $(HOME)/.local/share/applications
ICON_DIR    := $(HOME)/.local/share/icons/hicolor/128x128/apps

.PHONY: build cli app install test

build: cli app install

cli:
	cargo build --release

app:
	npm run app:build

install:
	mkdir -p $(INSTALL_DIR) $(DESKTOP_DIR) $(ICON_DIR)
	cp $(APPIMAGE) $(INSTALL_DIR)/$(APP_NAME).AppImage
	chmod +x $(INSTALL_DIR)/$(APP_NAME).AppImage
	cp src-tauri/icons/128x128.png $(ICON_DIR)/$(APP_NAME).png
	printf '[Desktop Entry]\nType=Application\nName=aissistant\nComment=Local-first memory graph\nExec=%s/$(APP_NAME).AppImage\nIcon=$(APP_NAME)\nTerminal=false\nCategories=Utility;\nStartupWMClass=aiss-app\n' "$(INSTALL_DIR)" > $(DESKTOP_DIR)/$(APP_NAME).desktop
	-update-desktop-database $(DESKTOP_DIR) 2>/dev/null
	-rm -f ~/.local/share/icons/hicolor/icon-theme.cache 2>/dev/null
	-gtk-update-icon-cache -t ~/.local/share/icons/hicolor 2>/dev/null

test:
	cargo test
