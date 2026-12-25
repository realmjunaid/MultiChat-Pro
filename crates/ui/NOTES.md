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

## Cost of the animations

Same run on 2026-12-25 before and after they were added, one after the other, with the window visible
(Windows draws nothing for a covered one). CPU time: 500 messages scrolled 1.81 s and 1.58 s, 100
chats opened 1.56 and 1.39, 200 chats with pictures scrolled 1.08 and 0.97, 20 messages sent 1.12 and
0.95, dialog opened or closed 20 times 0.30 and 1.12, 30 s idle 0.11 and 0.08. Private memory at the
end 15.7 and 15.8 MB. Runs differ by about a third.

Two rules keep it so:
- `animate` on a binding starts again whenever something it reads is set, even to the same value. In
  a row it may read the pointer only, never the row's data. The test
  `a_changed_row_starts_no_animation` checks this.
- No `opacity` on a message.

## Screenshots

`cargo run -p app-ui --example screenshots -- docs/screenshots` renders without opening a window.

## Look

Colours were checked on 2026-12-25 against the CSS variables of the public web login page. Sizes and
spacing were not measured against the official app. The font is Segoe UI; the official web page asks
for Roboto.
