# UI notes

## Renderer: software

Measured 2026-12-25 with `examples/exercise.rs` in a release build: 1200x760 window at 100% scale,
Windows 11, Intel UHD Graphics, demo data only (no engine, no database). Private working set, MB:

| Phase | Software | FemtoVG (OpenGL) |
|---|---|---|
| Started | 9.1 | 40.8 |
| Chat open | 9.3 | 42.0 |
| Scrolled through 500 messages | 9.4 | 40.2 |
| 100 chats opened | 9.5 | 41.0 |
| Idle 10 s | 8.8 to 9.5 | 38.8 |

CPU time for the whole run was 2.0 s against 5.9 s. Bangla conjuncts and colour emoji come out the
same in both, because Slint shapes text with the same code for each. FemtoVG adds the GPU driver's
memory and gives nothing back here, so only the software renderer is built in.

To repeat: `cargo build --release -p app-ui --example exercise [--features femtovg]`, start it with
`SLINT_BACKEND=winit-software` or `winit-femtovg`, and read the process's private working set as it
prints each phase.

## Memory with profile pictures

Same run on 2026-12-25 after phase 2, software renderer, private working set in MB: started 10.7,
chat open 10.8, 500 messages 11.3, 100 chats opened 11.1, idle 11.6, after scrolling slowly through
200 chats with pictures 14.2, then idle 14.1. At most 100 decoded pictures (98 px, 38 kB each) are
kept per `Avatars`.

## Screenshots

`cargo run -p app-ui --example screenshots -- docs/screenshots` renders without opening a window.

## Look

Colours were checked on 2026-12-25 against the CSS variables of the public web login page. Sizes and
spacing were not measured against the official app. The font is Segoe UI; the official web page asks
for Roboto.
