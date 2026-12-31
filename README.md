<p align="center"><img src="docs/banner.png" width="100%" alt="TinyWispr. Hold a key, speak, let go. Nothing leaves your PC."></p>

<h1 align="center">TinyWispr</h1>
<p align="center"><b>Private voice typing for Windows.</b><br>Hold a key and speak. When you let go, the words appear where you were typing.</p>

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
<a href="https://github.com/MeHashOnHold/tinywispr/releases/latest"><b>Download</b></a> · <a href="#install">Install</a> · <a href="#use">Use</a> · <a href="#speed">Speed</a> · <a href="#build">Build</a>
</p>

<p align="center"><img src="docs/dictation.webp" width="820" alt="Ctrl and Space are held, the words appear at the text cursor while speaking, and the finished text stays in the message box"></p>

TinyWispr recognises speech on your own PC with Telegram's [TinyASR](https://github.com/dkaraush/tinyasr) engine. It has no account and no tracking, and it goes online only when you download a language.

- It types into nearly any app and puts your clipboard back afterwards. It never presses Enter for you.
- If it cannot paste the text, it leaves the text on the clipboard. If recognition fails or the PC goes down while you speak, you can try the recording again from History.
- The installer is 42 MB and includes English. You can add 72 more languages in the app, at 30 to 40 MB each.

## Install

You need 64-bit Windows 10 or 11.

1. Download `TinyWispr_<version>_x64-setup.exe` from [Releases](https://github.com/MeHashOnHold/tinywispr/releases/latest).
2. Run it. It does not ask for administrator rights.
3. The installer is not signed yet, so Windows may warn you. Choose *More info*, then *Run anyway*.

TinyWispr keeps your settings, history, recordings and languages in `%LOCALAPPDATA%\io.github.mehashonhold.tinywispr`. The uninstaller asks whether to delete them.

## Use

| | |
|---|---|
| Hold **Ctrl + Space** | Speak, then let go |
| Tap **Ctrl + Space** | Speak hands-free, then tap again to finish |
| **Esc** | Cancel |
| Click the tray icon | Open your last dictation, history, words and settings |

Your words appear at the text cursor while you speak. If Windows does not report where the cursor is, they appear at the bottom of the screen. You can turn the live words off in Settings to save battery, and only a small wave stays.

**Languages.** Switch on the ones you speak, and TinyWispr picks the right one for each dictation. Keep to one language at a time, because it does not handle two in one sentence well.

**Words.** Add the names it should know. You can also add fixes for what it keeps mishearing, so that "Jemini" becomes "Gemini".

**History.** TinyWispr keeps your dictations until you delete them, or deletes them after 7 or 10 days if you prefer. It also keeps your last 10 recordings so you can try them again. Settings can change that to 50 or none.

### If something does not work

- **The shortcut does nothing.** Another app may be using it, and other dictation apps often use Ctrl + Space too. TinyWispr's panel tells you when this happens. Close the other app or pick another shortcut in Settings.
- **The text does not appear in an app that runs as administrator.** Windows blocks keys sent from normal apps there. TinyWispr copies the text instead, so press Ctrl + V.

## The panel

<table><tr>
<td width="34%"><img src="docs/panel.webp" alt="The small panel grows into History, Words, Settings and Languages"></td>
<td>

Click the tray icon to see your last dictation and copy it. The same panel grows when you open History, Words or Settings.

Windows draws the panel itself, with no browser inside. The program is 5 MB.

It can be light or dark, or follow Windows.

</td>
<td width="34%"><img src="docs/touch.webp" alt="The highlight glides between the settings, a switch slides, a list grows out of its row"></td></tr></table>

<p align="center"><img src="docs/pages.png" alt="The History, Words, Settings and Languages pages in dark and light"></p>

## Speed

Measured on a laptop with an Intel i3-8145U, 2 cores and Windows 10.

| | |
|---|---|
| Processor use while idle | 0 % |
| Wait for the text after 3 seconds of speech | 0.41 s, measured in version 0.1 with the same engine |
| Installer, including the English dictation model | 42 MB |
| Private memory before the first dictation | 11 to 12 MB |
| Private memory for 30 seconds after a dictation, while the speech model stays loaded | about 100 MB |
| Private memory after the model unloads | about 17 MB, of which about 4 MB stays in RAM |

When you dictate again later, the model loads while you are already speaking.

## Command line

`tinywispr-cli.exe` reads your history and edits your words, even when the app is closed. The installer puts it in `%LOCALAPPDATA%\TinyWispr`.

```
tinywispr-cli history [--since 7d|24h|2026-12-31] [--limit N] [--json]
tinywispr-cli words list [--json]
tinywispr-cli words add "Gemini" [--heard "Jemini" --heard "Jamini"]
tinywispr-cli words remove "Gemini"
```

The `skill` folder beside it teaches an AI agent to find misheard words in your history and add them. Copy `skill\tinywispr` into your agent's skills folder, for example `%USERPROFILE%\.claude\skills`.

## Build

You need [Rust](https://rustup.rs) with the MSVC toolchain. The installer also needs [NSIS](https://nsis.sourceforge.io) 3.

```powershell
cargo run -p tinywispr-core --example fetch_included   # once: the bundled models, 40 MB, checked by SHA-256
cargo run -p tinywispr                                 # keeps its data in target\dev-data
cargo test --workspace                                 # opens a small test window for a few seconds
powershell -ExecutionPolicy Bypass -File app\package.ps1   # the installer
```

`cargo test` skips the tests that press keys or use the clipboard. To run them, close other dictation apps and leave the PC alone until they finish.

```powershell
cargo test -p tinywispr-core --test win_keys --test win_paste -- --ignored --test-threads=1
cargo run -p tinywispr --example e2e_verify            # the whole app, dictating a recording into Notepad
```

| Folder | What is in it |
|---|---|
| `core/` | Dictation, recognition, history and languages, plus the keyboard, microphone and paste code |
| `app/` | Start-up, the thread that connects the parts, and the installer |
| `glass/` | The panel, live words and tray icon |
| `cli/` | `tinywispr-cli` |
| `vendor/tinyasr/` | The recognition engine, with [one small change](vendor/tinyasr/PATCHES.md) |
| `tools/` | Scripts that photograph and film the window for tests and this page |

Found a problem or have an idea? [Open an issue](https://github.com/MeHashOnHold/tinywispr/issues).

## Licence

TinyWispr is [GPL-3.0-only](LICENSE). It uses:

- [TinyASR](https://github.com/dkaraush/tinyasr) by Telegram for the engine and all speech models, under Apache-2.0. Telegram trained the models primarily on [YODAS v3](https://huggingface.co/datasets/espnet/yodas3), CC BY 3.0.
- [Silero VAD](https://github.com/snakers4/silero-vad) to find speech in the sound, under MIT.
- The [Lexend Deca](https://github.com/googlefonts/lexend) font, under SIL OFL 1.1.
- The Rust libraries listed in [THIRD-PARTY.txt](app/THIRD-PARTY.txt).

TinyWispr is not affiliated with Telegram or Wispr Flow.
