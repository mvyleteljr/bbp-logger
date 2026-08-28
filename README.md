# Writing Construction Evidence MVP

This Rust prototype answers a narrow question:

> Which parts of a final document can be explained by keyboard input observed while its writing application was focused?

It does **not** record live document contents, reconstruct editor state, or claim definitive provenance.

## Components

### Recorder

The macOS recorder writes direct observations to JSONL:

- Monotonic timestamp and ordered event ID.
- Frontmost application bundle ID.
- Hardware key code and modifier flags.
- Unicode produced by the key under the active keyboard layout, when macOS provides it.
- Clipboard text read at observed Command-V paste actions.
- Focus changes and recording failures.

It does not use Accessibility or read text fields. Only Input Monitoring permission is required for keyboard events; Command-V clipboard reads use the standard macOS pasteboard API. The recorder has no idle polling: focused-app state is checked when a key arrives, and shutdown waits on a blocking signal pipe.

### Analyzer

The analyzer accepts the keyboard JSONL and a final UTF-8 text document. It:

1. Selects a target application, either from `--app` or the app with the most text-producing keys.
2. Builds typed segments, applying Backspace within each segment.
3. Breaks segments at shortcuts and cursor/navigation keys because their editing effect is unknown.
4. Finds exact multi-word runs shared by typed segments and the final document.
5. Matches remaining final-document runs against recorded clipboard values.
6. Labels spans `observed_as_typed`, `observed_on_clipboard`, or `not_observed_as_typed`.

`not_observed_as_typed` is an evidence gap, not proof of copy/paste. Text may have existed before recording or arrived through paste, dictation, autocorrect, an input method, programmatic insertion, or another unobserved path.

Likewise, `observed_on_clipboard` means that text appeared in a recorded clipboard item; it does not prove that a particular document occurrence was pasted.

## Build and test

```sh
cargo build --release
cargo test
```

## Permission

Enable **System Settings → Privacy & Security → Input Monitoring** for the executable or the application launching it. The recorder requests access on first launch unless `--no-permission-prompt` is passed. Stop and restart it after granting permission.

Accessibility permission is no longer required.

## Record keyboard evidence

```sh
target/release/writing-reconstruction record --output keys.jsonl
```

Write in the target application, then press Ctrl-C in the terminal to stop. A bounded run is also available:

```sh
target/release/writing-reconstruction record \
  --output keys.jsonl \
  --duration 120
```

A key event resembles:

```json
{
  "id": 42,
  "time_ns": 8312934000,
  "type": "key_down",
  "app": "com.apple.TextEdit",
  "data": {
    "keycode": 0,
    "flags": 0,
    "text": "a"
  }
}
```

Paste events include the full clipboard text, a session-local clipboard ID, and the triggering Command-V key-event ID. The pasteboard is never polled or read while idle. Keyboard and paste logs may contain sensitive material; keep the JSONL local and delete it when the experiment is finished.

JSONL writes use a 64 KB buffer, flush at most every two seconds during active input, and flush on orderly shutdown. This avoids a disk write for every keystroke.

## Analyze a final document

Export or save the final document as UTF-8 plain text, then run:

```sh
target/release/writing-reconstruction analyze \
  --events keys.jsonl \
  --document final.txt \
  --app com.apple.TextEdit \
  --output construction.json
```

Omit `--app` to select the application with the largest number of text-producing key events automatically.

`--min-words` controls the minimum exact word sequence accepted as typing evidence. Its default is 2:

```sh
target/release/writing-reconstruction analyze \
  --events keys.jsonl \
  --document final.txt \
  --min-words 3
```

Higher values reduce accidental matches from common words but leave more short typed phrases unexplained.

## Report

The JSON report includes:

- `target_app` and counts for every app seen in the keyboard log.
- Reconstructed chronological `typed_segments`.
- Word-level observed coverage.
- Recorded `clipboard_items` and their full text values.
- Ordered final-document `spans` with typed, clipboard, or unexplained evidence status.
- Exact matching runs linking document positions to typed segment indexes.
- Clipboard matching runs linking document positions to clipboard IDs.
- Explicit limitations and recorder failures in `warnings`.

## MVP limitations

- Only UTF-8 text documents are accepted. Pages, DOCX, and PDF extraction are not included yet.
- Keyboard evidence cannot observe text created before the recording or outside the recorded process context.
- Mouse-driven cursor and selection changes are invisible. Matching uses independent typed segments rather than claiming an exact edit history.
- Context-menu and Edit-menu pastes are not captured in the low-wakeup mode because there is no Command-V event.
- Backspace is modeled only within the current chronological segment. Forward Delete and navigation start a new segment.
- Input methods and composed text may not map one-to-one to physical key events.
- Word matching is case-insensitive and alphanumeric; punctuation is included in display spans but is not counted as matched evidence.
- Common repeated phrases can match the wrong occurrence. `--min-words 3` or higher is safer for repetitive documents.
