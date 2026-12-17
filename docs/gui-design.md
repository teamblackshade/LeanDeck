# LeanDeck GUI design for the Elgato Stream Deck layout

Date: 2026-12-15
Revised: 2026-12-18
Status: Implemented

## Purpose

This document gives the final design of the LeanDeck graphical user interface (GUI).
It replaces the initial draft and agrees with the code in the repository.
LeanDeck imported the Elgato configuration.
The hardware operated, but the GUI was the primary place to examine and change the configuration.
The initial GUI had five problems:

- The page switcher was above the key grid, not below it.
- The GUI had no controls to add or remove pages.
- The action editor had no raw JSON field when a schema was available.
- The autostart checkbox did not change the Windows startup state.
- When the window closed, LeanDeck stopped and its plugins stopped.

The final GUI corrects these problems.
It is still a native egui interface with no webview.

## Terms

- A **page** is one key layout for a device. In code, a page is a profile.
- The **key grid** is the rectangle of keys in the middle of the device view.
- The **page switcher** is the row of page controls below the key grid.
- The **top bar** is the strip at the top with the logo, selectors, search field, and menu.
- The **right panel** is the panel on the right with Keys and Plugins tabs.
- The **tray** is the Windows notification area for the LeanDeck icon.
- JavaScript Object Notation (JSON) is the text format for action settings.

## Goals

- Put the page switcher below the key grid, in the middle.
- Show the same key images in the GUI and on the device.
- Add controls to select, add, rename, mark, and remove pages.
- Add a form and a raw JSON editor for action settings.
- Operate the Windows autostart shortcut from the settings page.
- Keep LeanDeck in the tray when the window closes.
- Add no new crate and no webview.
- Keep the tray in the LeanDeck process and add no helper process.

## Non-goals

- Do not add themes or skins.
- Do not add a webview or an embedded browser.
- Do not add a left sidebar for device or page selection.
- Do not add a helper process.
- Do not add the tray icon again after Windows Explorer starts again.

## Layout

### Top bar

The top bar holds the LeanDeck logo, the device selector, and the page selector.
The page row also has controls to rename the page, make a profile, and remove the selected page.
The right side has an action search field, a settings control, and a menu.
The menu contains Refresh devices and pages, Settings, Remove current page, and Exit LeanDeck.
LeanDeck has no left sidebar.
The selectors in the top bar replace it.

### Right panel

The right panel has two tabs: Keys and Plugins.
The Keys tab shows the action library above the editor for the selected key.
The Plugins tab shows plugin management.
You can change the width of the right panel.

### Key grid

The device view shows the key grid in the middle.
Each cell has the same key image as the device.
Empty cells show their position number.
When you select a key, LeanDeck opens its action editor in the right panel.

### Page switcher

The page switcher is a row below the key grid, aligned to the middle.
It contains a star toggle, a button with the page number for each page in the page group, and a `+` button.
The selected page has a different style from the other pages.
A hover tooltip shows the page name and a hint about page removal.
A right-click on a page number opens a short menu with a remove command.

The star toggle adds or removes a favorite mark on the selected page.
The favorite list applies only to this LeanDeck session.
LeanDeck discards the list when the session ends.

The row stays visible on a single-page device. Thus, `+` is always available.
LeanDeck does not show previous or next arrow buttons and does not show a `1/3` counter.
Until you select a key, a short hint below the switcher tells you to select a key.

## Page management

### New page

When you select `+`, LeanDeck makes a blank page.
It does not add keys from the selected page and does not show a name dialog.
The automatic name uses the first page name in the page group of the selected page and the lowest free number from 2.
If the selected page has no page group, LeanDeck uses the selected page name as the base.
LeanDeck skips page names that are in use.

`create_profile(device, name, None)` makes the page with an empty key layout for the device.
LeanDeck adds the new page to the selected page group.
If the selected page has no group, LeanDeck makes a group from the selected page and the new page.
LeanDeck selects the new page and opens the rename field in the top bar.
The field contains the automatic name and has focus. You can type a new name immediately.

### Page selection and rename

When you select a page number or a page in the top-bar selector, LeanDeck uses `set_selected_profile`.
LeanDeck removes the previous page images, sends `willAppear` for the new page, synchronizes plugin state, and paints the device again.
The rename control opens a field in the top bar.
LeanDeck writes the new name with `rename_profile`.

### Page removal

Three controls start page removal:

- The remove control in the top bar.
- The remove command in a page-number context menu.
- The remove command in the menu.

If more than one page is available, each control opens the same confirmation dialog in the middle of the window.
The dialog shows the page name and tells you that LeanDeck removes key settings and images without recovery.
LeanDeck does not remove the last page.
It shows an error if only one page is left.

When you select Remove in the dialog, LeanDeck uses `delete_profile` and removes the page from the profile data and all page groups.
If LeanDeck removes the selected page, it selects the next page in the group.
If there is no next page, it selects the previous page.
If there is no previous page, it selects the first remaining page.
LeanDeck then paints the new page on the device.
Select Cancel to close the dialog without changes.

## Action editor

The editor keeps the raw JSON text in `json_text` and the parse error in `json_error`.
The two editor forms use `sync_settings_from_json_text` as the only write path.
Correct JSON updates `instance.settings` and sets `dirty`.
When the JSON text has a syntax error, LeanDeck shows a red error and disables Apply.
It keeps the last correct `instance.settings`.

With a schema, the form is above a collapsed section with the title Raw JSON.
LeanDeck shows this section closed by default.
The section has a short note and a text area of 12 rows.
Without a schema, the raw JSON editor is visible directly and has 16 rows.

When you change the form, LeanDeck writes the JSON text again.
It does this only when there is no parse error.
The two views then agree.

Apply uses `set_instance_settings`, writes the profile, and sends `didReceiveSettings` to the plugin.
Discard sets the settings, JSON text, and error state back to their initial values.
Editor tests examine correct and incorrect JSON.
They also make sure that incorrect JSON does not change the settings.

## Autostart

LeanDeck uses a shortcut in the Startup folder for your Windows account: `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\LeanDeck.lnk`.
The shortcut points to the LeanDeck program file and sets its working directory to the directory of `leandeck.exe`.

`autostart::is_enabled()` returns true when the shortcut file is present.
The settings checkbox reads this value, not `Settings.autolaunch`.
When you change the checkbox, `autostart::set_enabled` makes or removes the shortcut.
Each operation also removes the legacy `LeanDeck` value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
This cleanup prevents two autostart entries after an update.

On Windows, LeanDeck makes the shortcut through a hidden PowerShell command that uses `WScript.Shell`.
LeanDeck uses `CREATE_NO_WINDOW` and a hidden window style. No console window receives focus.
LeanDeck offers this feature only on Windows.

## Tray and window close

`gui/src/tray.rs` uses the `windows-sys` crate and does not add a new dependency.
`install` adds an icon through `Shell_NotifyIconW` with callback message `WM_APP + 1`.
It replaces the window procedure with `SetWindowLongPtrW` and keeps the original procedure.
The replacement procedure handles tray messages and sends all other messages to the original procedure.

The icon is the LeanDeck logo from `gui/assets/icon.ico`.
If the icon is not available, the tray uses the Windows default icon.
A left click on the tray icon shows the window and gives it focus.
A right click opens a menu with Open LeanDeck and Exit.
The menu uses `SetForegroundWindow` before `TrackPopupMenu`.

The window procedure sends `WM_PAINT` after a tray message.
When LeanDeck makes the window not visible, eframe does not receive `WM_PAINT`.
This message makes the GUI loop paint one frame and process the tray command.

When you close the window and the tray is available, LeanDeck cancels the close and makes the window not visible.
It also releases texture and render caches.
After a short delay, it trims the working set of the LeanDeck process and plugin processes.
If LeanDeck cannot install the tray icon, LeanDeck does not cancel the close. You can then close LeanDeck without a problem.

When you select Exit in the tray, LeanDeck marks an exit request.
The UI loop sets the `quitting` flag, sends `ViewportCommand::Close`, and adds one more frame.
The close then uses the usual shutdown path, which uses `deactivate_plugins`.
The tray does not use `process::exit`.
On exit, `on_exit` removes the tray icon before eframe destroys the window.

Known limitation: When Windows Explorer starts again, the tray icon can disappear.
LeanDeck does not add the icon again after the `TaskbarCreated` message.

## Acceptance criteria

- The page switcher stays below the key grid, in the middle.
- A page number selects its page, and the selected page has a different style.
- `+` makes a blank page, adds it to the page group, selects it, and opens the rename field.
- The top bar, page context menu, and menu open the same removal dialog.
- LeanDeck does not remove the last page, and page removal selects an available page.
- When the JSON text has a syntax error, LeanDeck shows an error, keeps the last correct settings, and disables Apply.
- The autostart checkbox agrees with the Startup folder shortcut state.
- When you close the window, LeanDeck stays in the tray. The tray can show the window again, and its Exit command stops LeanDeck and its plugins.
- If LeanDeck cannot install the tray icon, LeanDeck does not cancel the window close.
