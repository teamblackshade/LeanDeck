# Device display problem: root cause and correction

Date: 2026-12-14
Revised: 2026-12-18
Status: Corrected

## Summary

LeanDeck found the Stream Deck XL and held its HID handle.
The Default Profile file had data in 22 keys, and 68 images were available.
The device display stayed dark.
Three defects caused this problem:

- `device::update_image` accepted only data URIs. It did not accept the file paths from imported profiles.
- LeanDeck had no key-image renderer after the frontend changed from Svelte to egui.
- LeanDeck had no code path that sent the selected profile to the device.

## Evidence

### Device access

The device status was OK.
The device class was HIDClass, and the instance ID was `USB\VID_0FD9&PID_008F\<device serial>`.
Only `leandeck.exe` held the HID handle.

### Profile data

The Default Profile file had data in 22 keys.
The image directory had all 68 images.

The first import wrote relative image paths.
The path rewrite did not find those paths. It removed the value of the `image` field.

### Image input in the backend

`core/src/device.rs::update_image` used the data URI format for each `image` value.
The code used `image.split_once(',').unwrap().1` and decoded the second part as base64.
A file path does not have this data URI structure.
The code did not decode a file path.

### No key renderer

The previous webview frontend made each key image in a Svelte `DeviceView`.
A canvas puts the background color, the scaled image, the title text, and the OK or error icon together.
`canvas.toDataURL("image/jpeg")` converts the result to a data URI.
The frontend sends this URI to the backend, and the backend writes it to the device.
The device shows the final image, not the source image file.

Upstream issue 518 identifies the frontend as the source of the device image.
After the frontend changed to egui, LeanDeck painted only its own window.
It did not send key images to the device.
`rerender_images` sent an event for the removed Tauri frontend, but no code received the event.

### No device output path

No function in LeanDeck used the selected profile to write keys to the device.
The three defects occurred together.
Each correction was necessary.

### Related upstream changes

Three upstream changes occurred in the same image path.

- Change 540 sends `willAppear` to active action instances after a plugin install.
- Change 541 keeps plugin images when an action instance is new or moves.
- Issue 518 shows dark devices after fast profile switches.

These changes show that an active sender must keep the device images up to date.

## Root causes

| Defect | Location | Effect |
|---|---|---|
| 1. Data URI only | `core/src/device.rs` | Image files from imports did not load. |
| 2. No key renderer | Missing component | Keys had no background, image, or text. |
| 3. No device output path | Missing path | The device stayed dark. |

The three defects occurred together.
A correction to one defect only did not make the device operate correctly.

## Correction

LeanDeck corrects all three defects in `leandeck-core`.
The correction does not use the graphical user interface (GUI).

- **Image input.** `core/src/image_source.rs::resolve_image_bytes` converts a data URI or a file path to bytes. Unit tests include data URIs, file paths, a missing file, and a Windows path with a comma. `device::update_image` uses this function for each image.
- **Key image.** `core/src/render.rs` paints the background, the scaled image, and the text with `ab_glyph`. It uses `FontArc::try_from_slice` on a memory-mapped font. Thus, it does not read the full font into private memory. `core/src/key_render.rs` makes a 144-pixel square JPEG data URI. It keeps one canvas for each key position and replaces the canvas when the key data changes.
- **Device output.** `core/src/renderer.rs` contains `render_key`, `push_key`, `render_profile`, and `initial_render`. `render_profile` writes the built-in keys and makes empty keys black. It skips keys that a plugin controls. For those keys, it sends `willDisappear` and then `willAppear`. The plugin then sends a new image. `push_key` discards images from a page that is no longer selected.
- **Use in LeanDeck.** LeanDeck uses the renderer for device registration, page selection, plugin image or title changes, clock updates, and wake from sleep. The GUI also uses the same key renderer. The preview and hardware show the same image.

### Lock correction

`register_device` first held the profile write lock while it used `render_profile`.
That function tried to get the same lock and stopped.
The code first collects the instances, releases the lock, sends `willAppear`, and then uses `render_profile`.

## Verification

Commit `e2f4cce` imported 8 profiles with 165 keys and 68 images.
The device showed 32 keys with no image push error.
Five plugins started.
The core tests include the four image source tests.

LeanDeck does not start HTML-only plugins because it has no webview.
This limit is different from the display problem.
