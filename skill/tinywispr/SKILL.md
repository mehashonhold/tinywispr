---
name: tinywispr
description: Teach TinyWispr, the offline voice-typing app, the names and terms it keeps mishearing, by reading its recent dictation history. Use when the user asks to improve TinyWispr's recognition, fix words it gets wrong, add names to it, or look at what they dictated.
---

# TinyWispr words

`tinywispr-cli.exe` is in TinyWispr's install folder, `%LOCALAPPDATA%\TinyWispr`. It works whether or not the
app is running.

```
tinywispr-cli history [--since 7d|24h|2026-12-31] [--limit N] [--json]
tinywispr-cli words list [--json]
tinywispr-cli words add "Gemini" [--heard "Jemini" --heard "Jamini"]
tinywispr-cli words remove "Gemini"
```

A **name** makes the recognizer lean towards that spelling. A **fix** (`--heard`) replaces one spelling with
another in every later dictation.

## Steps

1. Read the recent history: `history --since 7d --json`. Read the current words: `words list --json`.
2. Find words that are misheard again and again: one name or term written in several ways, a word that makes no
   sense where it stands, a spelling that differs from the rest of the context. One odd word once is not enough.
3. Check the real spelling before adding it: from the user's files or projects, or by looking up the public
   name. If you cannot confirm it, ask.
4. Add it: `words add "Name"`, with `--heard` for each wrong spelling that is safe to replace.
5. Report a table: name added, spellings replaced, where you saw them, and the command that undoes it.

## Rules

- If the misheard form is an everyday word or a real name ("coal" for "Cole"), add the name only, never a fix.
  A fix would change every correct use of that word.
- Never remove words, change settings, or upload or send the history anywhere unless the user asks. The history
  is private: quote only the few words needed to explain an addition.
- Undo with `words remove "Name"`. It removes the name **and every fix that writes it**, including ones that
  were there before you. So note from step 1 what already existed, and in that case say which `words add`
  command puts the old fixes back.
