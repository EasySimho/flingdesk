# Contributing

Bug reports, ideas and pull requests are welcome.

**Bugs:** say which versions of macOS and Windows you have, what you did, what happened, and attach the log (it has no titles, web addresses or contents, but an error may name a file).

**Code:** `./build.sh` runs the tests and builds both programs from a Mac. Before a pull request, `cargo fmt` and `cargo clippy --all-targets` must be clean for the Mac and for `x86_64-pc-windows-gnu`. For anything big, open an issue first.

## Map

| | Shared | Mac | Windows |
| --- | --- | --- | --- |
| App, menu, setup | `app` | `mac_app` | `win_app` |
| Pairing, network, messages | `pair`, `net`, `proto` | | |
| Mouse and keyboard | `layout`, `keymap`, `client` | `mac` | `win`, `win_cursor` |
| Clipboard and files | `clip`, `bulk` | `mac_ui` | `win_ui` |
| Reopening windows | `reopen`, `project`, `dav` | `mac_apps` | `win_apps` |
| Live windows | `video`, `codec` | `mac_video`, `mac_codec` | `win_video`, `win_codec` |
| Sound | `audio` | `mac_audio` | `win_audio` |

The Mac listens and the PC connects, with four connections: input, bulk, video and audio, so a big file never slows the mouse down. `VERSION` in `proto.rs` goes up whenever the messages change.

Some tests are ignored because they use the real clipboard, pointer or Finder: `cargo test -- --ignored`, on a desktop you're not using.
