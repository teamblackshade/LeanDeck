# LeanDeck GUI layout: implementation plan and record

Date: 2026-12-15
Revised: 2026-12-18
Status: Complete

## Purpose

This file was the implementation plan for the LeanDeck graphical user interface (GUI) layout work.
`JSON` means JavaScript Object Notation.
The repository contains the final code.
This revision replaces the initial code examples with a short record of the result.
The design specification is in `docs/superpowers/specs/2026-12-15-gui-align-elgato-design.md`.

## Constraints

- Add no crate. Use only the `windows-sys` 0.61 dependency that the project declares.
- Do not use a webview or an embedded browser.
- Keep the tray in the LeanDeck process and add no helper process.
- Send the tray Exit command through the usual shutdown path and `deactivate_plugins`.
- Do not use `process::exit` for a usual exit.
- Keep the core tests satisfactory and the release build free of warnings.

## Task record

### Task 1: Page switcher placement

Status: Complete.

- Move the page controls from above the key grid to a row below it, aligned to the middle, in `gui/src/app.rs`.
- Add a star toggle at the left of the page numbers, as in the Elgato layout.
- Keep the page number buttons, the `+` button, the selected style, and the hint below the row.
- Do not add previous or next arrows and do not add a `1/3` counter.
- Keep the row on single-page devices. Thus, `+` stays available.

### Task 2: Page creation

Status: Complete.

- The initial plan used a name dialog and keys from the selected page. The final implementation does not.
- `+` uses `add_page_auto` and makes a blank page with `create_profile(device, name, None)`.
- The automatic name uses the first page name in the group and the lowest free number from 2.
- LeanDeck adds the page to the selected group. If there is no group, LeanDeck makes one from the selected page and the new page.
- LeanDeck selects the new page and opens the rename field in the top bar.
- A new page has the same number of key slots as the device, and all slots are empty.

### Task 3: Raw JSON editor

Status: Complete.

- `gui/src/editor.rs` keeps the editor text as a string in `json_text`.
- With a schema, the form is above a collapsed section with the title Raw JSON. Without a schema, the raw editor is always visible.
- `parse_json_text` examines the text. When the JSON text has a syntax error, LeanDeck shows an error, keeps the last correct settings, and disables Apply.
- Correct JSON updates `instance.settings` and sets `dirty`.
- Discard puts the initial settings back and removes the error.
- Form changes rewrite the JSON text only when there is no parse error.
- Four editor tests examine correct and incorrect JSON and make sure that the settings change only after correct input.

### Task 4: Autostart

Status: Complete with a different mechanism.

- Commit `64e8550` first wrote a value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
- Commit `59a61d8` changed the mechanism to a visible shortcut: `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup\LeanDeck.lnk`.
- `gui/src/autostart.rs` examines the shortcut with `is_enabled`.
- `set_enabled(true)` makes the shortcut through a hidden PowerShell command that uses `WScript.Shell`. `set_enabled(false)` removes the shortcut.
- Each path removes the legacy Run value. An update cannot start LeanDeck two times.
- The settings checkbox uses the shortcut state. `Settings.autolaunch` is not the source of truth.
- The manual test `toggle_writes_startup_shortcut` changes the real Startup folder. It operates only with `--ignored` and puts the previous state back.

### Task 5: Tray and exit

Status: Complete.

- `gui/src/tray.rs` adds the icon with `Shell_NotifyIconW` and callback message `WM_APP + 1`.
- It replaces the window procedure with `SetWindowLongPtrW`. All messages other than tray messages go to the original procedure.
- Left click shows the window and gives it focus. Right click opens a menu with Open LeanDeck and Exit.
- The icon comes from `gui/assets/icon.ico` and falls back to the system icon if it is not available.
- When LeanDeck makes the window not visible, eframe does not receive `WM_PAINT`. The tray code sends `WM_PAINT` to make eframe paint one frame and process the command.
- The tray Exit command sets an exit request. The UI loop marks `quitting`, sends `ViewportCommand::Close`, and adds one more frame. Shutdown then uses `deactivate_plugins`.
- If LeanDeck cannot install the tray icon, LeanDeck does not stop the window close.
- On exit, `on_exit` removes the tray icon before eframe destroys the window.

### Task 6: Page removal and blank pages

Status: Complete in commit `ae005c2`.

- Page removal has three entry points: the top-bar control, the page-number context menu, and the menu.
- If more than one page is available, each entry point opens the same confirmation dialog and uses `delete_page`.
- LeanDeck keeps at least one page.
- If LeanDeck removes the selected page, it selects the next page in the group.
- If there is no next page, it selects the previous page.
- If there is no previous page, it selects the first remaining page.
- `delete_profile` removes the page from the profile data and all page groups. If LeanDeck removed the selected page, it then paints the fallback page.
- `add_page` passes `None` as the template. A new page is blank.

### Task 7: Verification

Status: Complete.

- Core tests: 44 passed.
- GUI tests: 10 passed and 1 ignored. The ignored test changes the real Startup folder.
- Release build: no warnings.
- Manual checks showed correct operation of the page controls, blank-page creation, and page removal.
- Manual checks showed correct operation of the raw JSON editor, the autostart shortcut, and window show from the tray.
- Manual checks also showed that exit stops LeanDeck without remaining processes.
