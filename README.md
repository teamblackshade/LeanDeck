# LeanDeck

LeanDeck is a native, lightweight Windows desktop host for Elgato Stream Deck. It uses Rust and has a compact egui interface.

LeanDeck controls Stream Deck hardware directly. It also runs plugins built for the Elgato Stream Deck SDK over the local WebSocket protocol. It does not use a webview.

![LeanDeck main window](docs/screenshots/main.png)

## Features

- **Native desktop interface**: LeanDeck draws its interface with egui and glow (OpenGL).
- **Stream Deck plugin compatibility**: LeanDeck runs plugins that use the local WebSocket protocol. LeanDeck starts Node.js plugins on demand for the active page only. It stops them immediately when the page no longer references them. Node heap caps and a compile cache keep memory use low.
- **Built-in actions**: LeanDeck runs common actions directly, without a plugin process. These include hotkeys, text entry, media and brightness keys, and page or profile navigation. Other actions open files, apps, and URLs.
- **Native key image renderer**: LeanDeck composes and rasterizes key images in Rust. It also draws the key text.
- **Pages and profiles**: A page is one key layout for a device. LeanDeck stores each page as a profile in its data files.
  - The top bar has device and page selectors. You can rename a page in place.
  - The `+` button creates a blank page.
  - LeanDeck asks for confirmation before it removes a page. It always keeps at least one page.
  - The star toggle marks the selected page as a favorite for the current session. The page switcher sits below the key grid.
- **Right panel**: The right panel keeps the action library and plugin management. It has two tabs, Keys and Plugins. The Keys tab shows the action library. The Plugins tab shows plugin management. Drag an action from the Keys tab to a key. You can also select a key and click an action. LeanDeck asks for confirmation before it replaces another action.
- **Action editor**: Select a key, an encoder, or an info bar action. The action editor opens in a panel at the bottom of the device area. The panel sits below the key grid. The right panel is separate and keeps its full height. LeanDeck hides the panel unless you select an action. Drag the top edge of the panel to change its height. The default height is 300 px. Multi Action containers open at 360 px. The panel height comes from the device area height. LeanDeck keeps 160 px for the key grid above the panel. The panel has pinned footer buttons. It keeps them visible while its content scrolls. In a standard action editor, the Apply, Discard, Test, Delete, and Open plugin panel buttons stay visible. In a Multi Action container, only the child list scrolls. The Add controls and footer buttons stay visible. The key grid area scrolls when the panel needs more space. When the plugin provides `settings-schema.json`, LeanDeck shows a form built from that schema. You can also edit the settings as raw JSON (JavaScript Object Notation). LeanDeck shows an error for invalid JSON and does not apply it. Open Application has fields for the app path, arguments, foreground behavior, and long-press behavior. Open Application follows the Start Menu shortcut when an app changes its executable name. Hotkey has a shortcut recorder. Select a slot and click **Record**. Then press the shortcut. You can press the keys together or one at a time. LeanDeck blocks keyboard input when it records. System shortcuts thus do not run. Hotkey also has common presets, such as Copy, Paste, and Screenshot. The recorder shows each slot as a readable key combination. It saves the same `Hotkeys` data shape as the official profile. You can still open Raw JSON for advanced fields.
- **Key appearance**: Select a key. In the key settings panel, set the title, title color, title alignment, font size, background color, and icon scale. You can select a custom icon file or clear the override. Two-state actions have a state selector. LeanDeck saves these values to the profile and redraws the key.
- **Quick-launch keys**: An Open Application key shows its title at the bottom of the key. A short press starts the app when it is not open. If the app is open, a short press brings its main window to the front. LeanDeck gives the keyboard focus to that window. This also works after you minimize the window or hide it in the tray. The official **bring to front** option is on by default. Clear it in the action editor to keep the app in the background. A long press quits the app.
- **Pages and folders**: Go to Page and Page Indicator work with the page group. Exit returns to the parent folder on a short press. A long press returns to the root page. A folder can auto-exit after 0 to 60 seconds of no key presses. Renaming a page keeps it in the page group. LeanDeck places a page copy right after the original. A profile holds at most 10 pages.
- **Profile archive**: Export one profile to a `.streamDeckProfile` file and import it on another device or machine. Images stay in the archive.
- **Multi Action family**: LeanDeck has Multi Action, Multi Action Switch, Random Action, and Delay. The child list supports add, delete, and up or down movement. Each child has two delays: Virtual Key Press and Next Action. A child with two states has an output state selector. Multi Actions do not change the saved state of a child. Multi Action Switch alternates between the primary and secondary sequences. Random Action runs one child at a time. Built-in child actions run directly.
- **Encoders, touch strip, and info bar**: LeanDeck shows encoder and info bar slots below the key grid. These slots are for Stream Deck Plus, Plus XL, and Neo devices. Select a slot, then click an action to place it. You can also drag an action to the slot. You can copy, delete, or edit the action. Neo touch points have their own row. Drag a slot with an action to an empty slot to move it. Drag it to an occupied slot to swap the two actions.
- **Plugin Property Inspector**: When the selected action changes, LeanDeck sends `propertyInspectorDidAppear` and `propertyInspectorDidDisappear` to the plugin. Use **Open plugin panel** in the action editor to open the plugin Property Inspector in the default browser. LeanDeck connects it to the plugin WebSocket with the standard Property Inspector protocol.
- **Key grid actions**: Right-click a key with an action to edit, copy, create a copy, or delete it. Right-click an empty key to paste a copied action. Press Delete to remove the selected action. Use `Ctrl+C` and `Ctrl+V` to copy and paste an action. Press F2 to edit the selected action. Double-click a key to open its editor. LeanDeck does not run the action on a double-click. Drag a key with an action to an empty key to move it. Drag it to an occupied key to swap the two actions. Drag an action from the library to an occupied key to replace the action after confirmation.
- **Backup and restore**: The Settings page can back up all profiles to a ZIP file and restore them. Restore asks for confirmation and restarts LeanDeck.
- **Plugin files**: The Plugins tab can import Elgato plugins. It can also install a `.streamDeckPlugin` archive from a file. You can reload or remove a plugin.
- **Autostart**: You can start LeanDeck automatically when you sign in to Windows. LeanDeck uses a shortcut in the Windows Startup folder.
- **Tray behavior**: When you close the window, LeanDeck stays in the tray. While the window is hidden, LeanDeck trims the working sets of its process and its plugin processes.
- **Runtime stability**: The plugin HTTP server and foreground-app detection no longer block the async runtime. Page switches stay responsive.
- **Input responsiveness**: LeanDeck writes all key images for a page into the device cache and flushes them together. Startup and page switches use one device flush, not one flush for each key. Open Application work runs outside the hardware input loop. Other keys stay responsive while an app starts or takes the focus.

![Plugins tab](docs/screenshots/plugins.png)

![Action editor](docs/screenshots/editor.png)

## Requirements

- LeanDeck runs on Windows 10 or 11 (x64).
- You need Node.js 20 or newer only for Node.js plugins.
- LeanDeck does not need the WebView2 runtime.

To build from source, you also need Rust stable with the MSVC toolchain (edition 2024).

## Install

1. Download `LeanDeck-1.0.14-x64-setup.exe` from [GitHub Releases](https://github.com/teamblackshade/LeanDeck/releases/latest).
2. Exit LeanDeck from the tray if it is open.
3. Run the installer. It installs for the current user and does not need administrator rights.
4. Start LeanDeck from the Start menu or the desktop shortcut.

The installer adds LeanDeck to the Start menu and starts it at sign-in. The desktop shortcut is an optional component and is off by default. You can change autostart in the LeanDeck settings.

Exit LeanDeck from the tray before you install a newer version.

## Build from source

Run these commands from the workspace root:

```powershell
cargo build --release -p leandeck-gui
cargo test --workspace
```

The release build produces `target\release\leandeck.exe`.

To build the Windows installer, install NSIS and run these commands in the `installer` folder:

```powershell
makensis /DVERSION=1.0.14 LeanDeck.nsi
```

The installer goes to `dist\LeanDeck-1.0.14-x64-setup.exe`.

The workspace has two crates:

| Crate | Role |
| --- | --- |
| `leandeck-core` (`core/`) | Device control, plugin hosting, profiles, built-in actions, and key rendering |
| `leandeck-gui` (`gui/`) | Native egui front end that builds the `leandeck` binary |

## Data locations

| Data | Location |
| --- | --- |
| Configuration and profiles | `%APPDATA%\opendeck` |
| Installed plugins | `%APPDATA%\opendeck\plugins` |
| Log file | `%LOCALAPPDATA%\opendeck\logs\leandeck.log` |

To import official Elgato plugins, use the Plugins tab in the app.

The folder names above are internal identifiers. LeanDeck keeps them unchanged so that saved profiles and installed plugins continue to work.

## License

You can use LeanDeck under the terms of the GNU General Public License v3.0 or later (GPL-3.0-or-later). See [LICENSE.md](LICENSE.md) for the full text.
