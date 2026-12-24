# Glide

**Pure-Rust Windows desktop assistant — zero Electron, zero Node.js, zero WebView2.**

*Ren Rust-desktopassistent för Windows — röst- och kommandostyrning över flera skärmar med Windows UI Automation, klickgenomsläppliga skärmöverlägg och Google Gemini Live.*

---

## Key Features

- **100 % Native Rust GUI (`eframe` / `egui` + Win32):** ~9,6 MB executable, instant startup, native Windows system tray (`tray-icon`), customizable global hotkey (`Ctrl+Space` / `Alt+Space` / `Ctrl+Shift+Space`), and automatic `WDA_EXCLUDEFROMCAPTURE` screenshot exclusion.
- **Google Gemini Live:** talk with Glide or write to it. It hears you, sees all your screens, or only the one you choose, and does the clicking. It can pause the music and turn up the volume, too. You need your own API key from [Google AI Studio](https://aistudio.google.com/api-keys).
- **Clicks the right thing:** the AI names what it wants to click, and Glide finds it by that name or by reading the text on your PC. When every row has the same button, it goes by what stands on the row. If it isn't sure, it looks closer before it clicks. In a long list, it scrolls to the name by itself.
- **Opens any app you have:** say its name, in Swedish or English, and it starts even if it wasn't running. Folders and websites work too.
- **You go first:** move the mouse and Glide waits. Say or write something new in the middle of a task and it changes course. Say “stop” and it stops what it's doing, but goes on listening. Turn off the microphone and the task goes on.
- **Hold to talk:** hold the global hotkey, say what you want and let go. A tap shows or hides Glide.
- **English and Swedish:** the whole app follows Windows or the language you choose.
- **Transparent Click-Through Win32 Overlays:**
  - Numbered UI Automation controls (`"Visa nummer"` / `"Show numbers"` → `"Klicka 7"` / `"Click 7"`) powered by `glide-uia.exe` (pure-Rust COM `IUIAutomation`).
  - Drawings: ask where something is and Glide circles it, points with an arrow and writes a label.
- **Starts before you finish:** say “Open Chrome and look for…” and Chrome opens while you're still talking. So do “scroll down” and a harmless click such as “click Customers”. A small Whisper model on your PC listens for that.
- **Instant Swedish & English Local Commands (zero AI latency):**
  - Open apps & folders: `"Öppna anteckningar"`, `"Starta Spotify"`, `"Open Calculator"`, `"Open Downloads"`
  - Scroll & shortcuts: `"Skrolla ner"`, `"Kopiera"`, `"Klistra in"`, `"Ny flik"`, `"Scroll down"`
  - Multi-monitor switching: `"Skärm 2"`, `"Byt skärm"`, `"Switch to screen 2"`
  - Diagnostics: `"Kolla min dator"` / `"Check my computer"`
- **Safety & Privacy First:**
  - Full batch validation before the first desktop action (`glide_core::validate::validate_steps`)
  - UIA target probing (`glide-uia.exe`) + 15-language risk classification (`classify_cost`)
  - Human-in-the-loop approval sheet with BiDi/control-char revelation (`visible()`), 400 ms click settle guard, and 24 s timeout-means-no
  - Looks again at the window, the text box and the place itself after you approve, before anything is clicked or typed
  - Windows DPAPI encrypted API key in `%APPDATA%\Glide\preferences.json`, stripped from all child environments

---

## Development & Building (Windows)

Requires **Rust 1.93+** (`cargo` / `rustc` MSVC toolchain) on Windows 10/11 (x64).

```powershell
cd rust
cargo test --workspace                                   # Run all Rust unit & security tests
cargo clippy --workspace --all-targets -- -D warnings    # Lint check
cargo run -p glide-app                                   # Run Glide from source
```

Build and package a standalone portable release (`dist\Glide-<version>-win-x64\` + `.zip` + `SHA256SUMS`):

```powershell
cd rust
cargo xtask release
```

---

## Architecture (`rust/`)

- `rust/glide-core` — Pure-Rust core library (Win32 capture/input/DPAPI, finding and starting apps, pixel/audio DSP, EN/SV command parser, batch validator, approval sanitizer, UIA geometry).
- `rust/glide-uia` — Isolated pure-Rust helper (`glide-uia.exe`) that finds things on the screen by name with Win32 COM `IUIAutomation`, and by reading text with Windows' own OCR.
- `rust/glide-app` — Native `eframe`/`egui` GUI, Win32 layered click-through overlay, WASAPI audio, the local Whisper server, and the conversation with Gemini Live (`Glide.exe`).
- `rust/xtask` — The build tool behind `cargo xtask release`: tests, builds, packs and signs. Not shipped.

---

## License

Released under the **MIT License** — see [LICENSE](LICENSE).
