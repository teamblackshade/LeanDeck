# LeanDeck

LeanDeck is a native Windows host for Elgato Stream Deck. It is written in Rust.

LeanDeck drives Stream Deck hardware directly. It uses an egui interface and OpenGL. It does not use a webview. It runs plugins for the Elgato Stream Deck SDK over the local WebSocket protocol.

![LeanDeck main window](docs/screenshots/main.png)

## Features

- **Native interface**: egui and glow (OpenGL). LeanDeck does not use a webview.
- **Plugin support**: plugins use the local WebSocket protocol. LeanDeck starts Node.js plugins on demand for the active page. It stops a plugin immediately when no page uses it. Node heap limits and a compile cache keep memory use low.
- **Built-in actions**: hotkeys, text entry, URL and app launch, and media or brightness keys run in the host. Page and profile navigation also run in the host. These actions do not need a plugin process.
- **Key renderer**: LeanDeck composes key images and text in Rust.
- **Pages**: use the top bar to select a device or page and to rename a page. `+` creates a blank page. Delete removes a page after a confirmation. LeanDeck always keeps at least one page. The star marks a page as a favorite for this session. The page switcher is below the key grid.
- **Keys and Plugins tabs**: the right side switches between the action library and plugin management.
- **Action editor**: the form uses the `settings-schema.json` from the plugin. You can also edit raw JSON. LeanDeck rejects invalid JSON and keeps the stored settings.
- **Autostart**: LeanDeck can start at sign-in through a shortcut in the Windows Startup folder.
- **Tray**: close the window to hide LeanDeck in the tray. LeanDeck trims the working sets of its process and plugin processes after it hides.

![Plugins tab](docs/screenshots/plugins.png)

![Action editor](docs/screenshots/editor.png)

## Requirements

- Windows 10 or 11, x64.
- Rust stable with the MSVC toolchain (edition 2024) to build from source.
- Node.js 20 or newer only for Node-based plugins.
- LeanDeck does not need the WebView2 runtime.

## Install

1. Download `LeanDeck-1.0.0-x64-setup.exe` from [GitHub Releases](https://github.com/teamblackshade/LeanDeck/releases/latest).
2. Run the installer. It installs for the current user and does not need administrator rights.
3. Start LeanDeck from the Start menu or the desktop shortcut.

Exit LeanDeck from the tray before you install a newer version.

## Build from source

Run these commands from the workspace root:

```powershell
cargo build --release -p leandeck-gui
cargo test --workspace
```

The release build writes `target\release\leandeck.exe`.

To build the Windows installer, install NSIS and run:

```powershell
cd installer
makensis /DVERSION=1.0.0 LeanDeck.nsi
```

The installer goes to `dist\LeanDeck-1.0.0-x64-setup.exe`.

| Crate | Role |
| --- | --- |
| `leandeck-core` (`core/`) | Device control, plugin hosting, pages, built-in actions, key rendering |
| `leandeck-gui` (`gui/`) | Native egui front end; builds `leandeck.exe` |

## Data locations

| Data | Location |
| --- | --- |
| Configuration and pages | `%APPDATA%\opendeck` |
| Plugins | `%APPDATA%\opendeck\plugins` |
| Log file | `%LOCALAPPDATA%\opendeck\logs\leandeck.log` |

Import Elgato plugins from the Plugins tab in the app. The folder names above are internal identifiers. LeanDeck keeps them unchanged for compatibility with current installations and pages.

## License

LeanDeck uses the GNU General Public License v3.0 or later (GPL-3.0-or-later). See [LICENSE.md](LICENSE.md) for the full text.
