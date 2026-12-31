# Patch backlog

Ideas and patches for TinyWispr. **One item, one pull request.** An item moves up to *Next* when it is really wanted; new ideas go to the end of their list with a new number. Numbers are never reused.

| Status | |
|---|---|
| **PR** | A pull request is open |
| **Next** | Decided, not started |
| **Design** | Needs a look or a decision first |
| **Later** | Wanted, no date |

## Patches

| # | Patch | Status |
|---|---|---|
| P1 | [The wave always stands left of the text cursor](#p1-the-wave-always-stands-left-of-the-text-cursor) | PR [#1](https://github.com/MeHashOnHold/tinywispr/pull/1) |
| P2 | [Focus, hover, click and drop-down lists that feel premium](#p2-focus-hover-click-and-drop-down-lists) | PR [#2](https://github.com/MeHashOnHold/tinywispr/pull/2) |
| P3 | [Less memory after a dictation](#p3-less-memory-after-a-dictation) | PR [#3](https://github.com/MeHashOnHold/tinywispr/pull/3) |
| P4 | [An icon that stays visible everywhere](#p4-an-icon-that-stays-visible-everywhere) | Design |

### P1. The wave always stands left of the text cursor
The cursor is the divider: wave on its left, words on its right. Up to 0.2.2 that works only where the space on the left is empty, so in the middle of a text the wave jumps to the right of the cursor.

### P2. Focus, hover, click and drop-down lists
- The selected or focused option gets a bolder, filled look instead of a thin stroke.
- Hover and click move smoothly, drawn by Windows' own compositor like the rest.
- Drop-down lists open with the same motion as the panel when it grows.

### P3. Less memory after a dictation
Idle, TinyWispr needs 11 to 12 MB. For five minutes after a dictation it keeps the speech model loaded, and Task Manager shows 80 to 100 MB. Loading the model takes about 0.3 s, which can happen while you are already speaking.

### P4. An icon that stays visible everywhere
- The tray mark is plain white on nothing, so on a white surface such as Task Manager it disappears. Give it a shade or an edge that reads on white **and** on black.
- Windows allows one fixed icon per program file. That one has to work on light and dark without help.
- Change the mark slightly while at it. Needs a few drafts to choose from.

## Features

### Writing
| # | Idea | Status |
|---|---|---|
| F1 | **Emails and links.** "sam at example dot com" becomes an address. The engine gets these wrong today. Join only when the result is plausible (a known ending such as com, org, dev), never touch "at" or "slash" in normal text. | Later |
| F2 | **Replace words.** Say a phrase, get other text; an empty text deletes it. Separate from Words, which also influences what is recognised. | Later |
| F3 | **Style.** No full stop at the end; all lowercase. Off by default. | Later |
| F4 | **Rules for single apps**, by the program that receives the text: for example lowercase in a chat app. | Later |
| F5 | **A second shortcut without changes**, which skips every fix and rule. | Later |
| F6 | **Try it** box: shows what the rules make of a sentence. | Later |
| F7 | **Self-correction.** "Tuesday, no, Wednesday" writes "Wednesday". TinyASR already drops "um" and repeated words, so only this part is missing. | Later |

Order of the steps: word fixes, addresses, global replacements, app rules, style. One plain function in `core/`, under 5 ms for 1,000 words; if a step fails, the text is pasted without it.

### Words
| # | Idea | Status |
|---|---|---|
| F8 | **Names in mixed case** ("TinyWispr") are rarely chosen by the engine from the name alone; today they need a fix as well. Try the lowercase form as an extra phrase. | Later |
| F9 | **Import words** from another dictation app or a file. | Later |

### Agents
| # | Idea | Status |
|---|---|---|
| F10 | **Install the skill with one click** into the agents that are found on the PC. Never overwrite a file TinyWispr did not write. | Later |
| F11 | **Ready prompts to copy**: find misheard words, change writing rules, sum up this week. Say plainly that the agent's provider can see the history the agent reads. | Later |
| F12 | `tinywispr-cli settings` and `writing`: list, get, set, try. All or nothing, through the running app. | Later |

### Sound
| # | Idea | Status |
|---|---|---|
| F13 | **Lower or mute other sound while dictating.** The old volume must always come back, after an error, a crash and a shutdown too. | Later |

### Look
| # | Idea | Status |
|---|---|---|
| F18 | **Mirror the live words for right-to-left languages**: wave on the right of the cursor, words to its left. | Later |
| F14 | Pages for Writing, Agents and Sound, if enough of the above is built to fill them. | Design |

### Getting it
| # | Idea | Status |
|---|---|---|
| F15 | **Signed installer**, so that Windows stops warning about it. | Later |
| F16 | **winget** package. | Later |
| F17 | **Tell about a new version**, only when asked to look for one. TinyWispr does not call home. | Later |

## Still to be tested on real PCs
Bengali and other added languages with real speech, windows of programs run as administrator, lock and sleep, several monitors, input methods (IME), screen readers, Explorer restarting, start with Windows.

## Decided against
| Idea | Why |
|---|---|
| Avoiding Bluetooth microphones | Nobody needs it yet. Pick the microphone in Settings. |
| Recognition on the graphics card | TinyASR is fast enough on two old processor cores; it would cost size and memory. |
| Rewriting text with AI | Needs a model outside TinyWispr, may send your text there, and adds seconds. |
| Recording and summing up meetings | A different app. |
