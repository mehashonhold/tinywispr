# TinyWispr glass

Run the gallery on Windows with `cargo run --release -p tinywispr-glass --example gallery -- --page settings --theme dark`.
It uses made-up data, never activates itself, ignores real pointer input and closes automatically. It does not start a key hook, audio capture or a model. The gallery uses synthetic caret positions and colors. Its Copy command leaves the clipboard alone.

| Option | Values |
|---|---|
| `--page` | home, history, words, settings, languages |
| `--theme` | dark, light |
| `--scale` | percentage such as 100, 125 or 150 |
| `--caption` | listening, words, long, rtl, finishing, message; `speak` plays a whole dictation |
| `--anchor` | x,y on the screen, the point the panel opens at |
| `--tray` | Add a temporary gallery icon |
| `--tray-state` | idle, paused, listening |
| `--tour` | Morph through all pages |
| `--seconds` | Lifetime after the tour, 6 by default |
| `--still`, `--solid` | Disable motion or force the opaque fallback |
| `--many`, `--empty`, `--preparing`, `--problem`, `--download` | Sample data and states |

From the workspace root, photograph the gallery over its test background with

```powershell
python tools/look.py target/release/examples/gallery.exe "--page history --many --tray --measure" target/history.png
```

The last argument is optional. `--measure` adds a ten-second sample. `--closed` hides the panel before sampling. The helper accepts `LOOK_CLICK` as semicolon-separated x,y pairs in client pixels, and `LOOK_KEY` as comma-separated virtual key numbers. It posts messages only to the new test window.

## Integration

Call `Ui::run` on the window thread with an `Arc<dyn Backend>` and `Options`. The ready callback receives a cloneable `UiHandle`. Publish it and return immediately. Backend methods run on a serial worker and can return short user-facing errors. Enqueue snapshots and events through the handle. The UI thread does not wait for a backend reply. The backend should publish a fresh state after external edits. The shared types (settings, theme, page, tray state) are those of `tinywispr-core`.

`change_settings` receives one edit; apply it to the current settings in the place that saves them, so that nothing written in between is lost. `panel_shown` is called when the tray opens the panel. A tray quit is delivered to `Backend::tray_action`, and the application decides when to call `UiHandle::quit`. `end_session` is the exception to "never wait": it runs on the window thread inside `WM_ENDSESSION`, so it must finish within a few seconds.

Use `set_caption` with a hidden event to dismiss the indicator, and pass perceptually scaled levels from 0 to 1 to `set_level`.

`Options::quiet` is for galleries and test instances: no focus and no real pointer input. `Options::fail_paints` makes that many paints fail, to test recovery.

Lexend Deca is embedded under the SIL Open Font License in [assets/OFL.txt](assets/OFL.txt). The PNG tray assets are copies of the repository's icons.

