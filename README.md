<p align="center"><img src="docs/banner.png" width="100%" alt="TinyWispr. Hold a key, speak, let go. Nothing leaves your PC."></p>

<h1 align="center">TinyWispr</h1>
<p align="center"><b>Private voice typing for Windows.</b><br>Hold a key, speak, let go: the words appear where you were typing.</p>

<p align="center">
<a href="https://github.com/MeHashOnHold/tinywispr/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/MeHashOnHold/tinywispr?style=flat-square&color=73628A&label=release"></a>
<a href="https://github.com/MeHashOnHold/tinywispr/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/MeHashOnHold/tinywispr/total?style=flat-square&color=73628A"></a>
<a href="https://github.com/MeHashOnHold/tinywispr/actions/workflows/check.yml"><img alt="Check" src="https://img.shields.io/github/actions/workflow/status/MeHashOnHold/tinywispr/check.yml?branch=main&style=flat-square&label=check"></a>
<a href="LICENSE"><img alt="Licence" src="https://img.shields.io/github/license/MeHashOnHold/tinywispr?style=flat-square&color=313D5A"></a>
<img alt="Windows 10 and 11" src="https://img.shields.io/badge/Windows-10%20%7C%2011-313D5A?style=flat-square">
<img alt="Written in Rust" src="https://img.shields.io/badge/Rust-native%20UI-FF8A5C?style=flat-square&logo=rust&logoColor=white">
<a href="https://github.com/MeHashOnHold/tinywispr/stargazers"><img alt="Stars" src="https://img.shields.io/github/stars/MeHashOnHold/tinywispr?style=flat-square&color=FF8A5C"></a>
</p>

<p align="center">
<a href="https://github.com/MeHashOnHold/tinywispr/releases/latest"><b>Download</b></a> · <a href="#use">Use</a> · <a href="#speed">Speed</a> · <a href="#build">Build</a> · <a href="PATCH-BACKLOG.md">What comes next</a>
</p>

<p align="center"><img src="docs/dictation.webp" width="820" alt="Ctrl and Space are held, the words appear at the text cursor while speaking, and the finished text stays in the message box"></p>

- **Offline.** Speech is recognised on your PC by Telegram's [TinyASR](https://github.com/dkaraush/tinyasr). No account, no tracking. The network is used only when you download a language.
- **Works in the box you are typing in**, in nearly any app. Your clipboard is put back afterwards. It never presses Enter for you.
- **Never loses your words.** If the text cannot be pasted it waits on the clipboard. If recognition fails, or the PC goes down while you speak, the recording is in History to try again.
- **Small.** English is included. 72 more languages, about 30 to 40 MB each, can be added in the app.

## Look

<table><tr>
<td width="34%"><img src="docs/panel.webp" alt="The small panel grows into History, Words, Settings and Languages"></td>
<td>

**A small panel that grows.** Click the tray icon: your last dictation is there to copy. History, Words and Settings open out of the same piece of glass.

**Drawn by Windows itself.** No browser inside: a 5 MB program that uses no processor time while it waits.

**Light and dark**, or whatever Windows is set to.

</td>
<td width="34%"><img src="docs/touch.webp" alt="The highlight glides between the settings, a switch slides, a list grows out of its row"></td></tr></table>

<p align="center"><img src="docs/pages.png" alt="The History, Words, Settings and Languages pages in dark and light"></p>

## Use

| | |
|---|---|
| Hold **Ctrl + Space** | Speak, then let go |
| Tap **Ctrl + Space** | Hands-free. Tap again to finish |
| **Esc** | Cancel |
| Click the tray icon | History, languages, words, settings |

While you speak, your words appear at the text cursor, or at the bottom of the screen where Windows does not say where the cursor is. Settings can switch that off, which leaves a small wave and saves battery.

**Languages.** Switch on the ones you speak and TinyWispr picks the right one each time. Use one language per dictation; mixing two inside a sentence does not work well.

**Words.** Add names it should know, and fixes for what it keeps mishearing.

**History** is kept until you delete it. Settings can delete dictations after 7 or 10 days.

**Nothing happens when you press the shortcut?** Another app may be using it (other dictation apps like Ctrl + Space too). TinyWispr's panel then says so. Close that app, or pick another shortcut in Settings.

**Apps running as administrator** do not accept keys from normal apps. The text is copied instead: press Ctrl + V.

## Install

Windows 10 or 11, 64-bit. Get `TinyWispr_<version>_x64-setup.exe` from [Releases](https://github.com/MeHashOnHold/tinywispr/releases/latest) and run it; it needs no administrator rights. The installer is not signed yet, so Windows may warn about it: choose *More info*, then *Run anyway*.

Settings, history, recordings and languages are in `%LOCALAPPDATA%\io.github.mehashonhold.tinywispr`. The uninstaller asks whether to delete them. By default the last 10 recordings are kept, so that they can be tried again; Settings can change that to 50 or none.

## Command line

`tinywispr-cli.exe`, in `%LOCALAPPDATA%\TinyWispr`, reads the history and edits the words, whether or not the app runs:

```
tinywispr-cli history [--since 7d|24h|2026-12-31] [--limit N] [--json]
tinywispr-cli words list [--json]
tinywispr-cli words add "Gemini" [--heard "Jemini" --heard "Jamini"]
tinywispr-cli words remove "Gemini"
```

The `skill` folder beside it teaches an AI agent to find misheard words in your history and add them.

## Build

Needs [Rust](https://rustup.rs) with the MSVC toolchain, and [NSIS](https://nsis.sourceforge.io) 3 for the installer.

```powershell
cargo run -p tinywispr-core --example fetch_included   # once: the bundled models, 40 MB, checked by SHA-256
cargo run -p tinywispr                                 # keeps its data in target\dev-data
cargo test --workspace                                 # opens a small test window for a few seconds
powershell -ExecutionPolicy Bypass -File app\package.ps1   # the installer
```

Tests that press keys or use the clipboard are ignored by default. To run them, leave the PC alone and close other dictation apps:

```powershell
cargo test -p tinywispr-core --test win_keys --test win_paste -- --ignored --test-threads=1
cargo run -p tinywispr --example e2e_verify            # the whole app, dictating a recording into Notepad
```

| Folder | |
|---|---|
| `core/` | Dictation logic, recognition, history, languages, and the keyboard, microphone and paste code |
| `app/` | The app: start-up, the thread that connects everything, and the installer |
| `glass/` | The panel, live words and tray icon, drawn by Windows itself (no web view) |
| `cli/` | `tinywispr-cli` |
| `vendor/tinyasr/` | The recognition engine, with [one small change](vendor/tinyasr/PATCHES.md) |
| `tools/` | Photographs and films the window for tests and for this page |

## Speed

Measured on a modest laptop (Intel i3-8145U, 2 cores, Windows 10):

| | |
|---|---|
| Processor use while idle | 0 % |
| Private memory before the first dictation, window open or closed | 11 to 12 MB |
| Installer | 42 MB |
| From letting go of the keys to the text appearing, for 3 seconds of speech (0.1, same engine) | 0.41 s |
| Private memory for 30 seconds after a dictation, while the speech model waits for the next one | about 100 MB |
| The same once the model is unloaded (0.2.2; later versions give more back) | about 31 MB, of which about 1 MB stays in RAM |

## What comes next

Planned patches and ideas are in the [patch backlog](PATCH-BACKLOG.md). One item, one pull request. Found a problem or have a wish? [Open an issue](https://github.com/MeHashOnHold/tinywispr/issues).

## Licence

TinyWispr is [GPL-3.0-only](LICENSE). It stands on:

- [TinyASR](https://github.com/dkaraush/tinyasr) by Telegram: the engine and all speech models, Apache-2.0. Trained primarily on [YODAS v3](https://huggingface.co/datasets/espnet/yodas3), CC BY 3.0.
- [Silero VAD](https://github.com/snakers4/silero-vad): finding speech in the sound, MIT.
- The [Lexend Deca](https://github.com/googlefonts/lexend) font, SIL OFL 1.1.
- The Rust libraries listed in [THIRD-PARTY.txt](app/THIRD-PARTY.txt).

[Dictagram](https://github.com/Evilenor/Dictagram) solved similar problems earlier and was worth learning from. TinyWispr shares no code with it. It is not affiliated with Telegram or Wispr Flow.
