<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="brand/logo-on-dark.svg">
    <img src="brand/logo.svg" alt="Flingdesk" width="420">
  </picture>
</p>

<p align="center"><b>Your Mac's mouse and keyboard, on your Windows PC too.<br>
And when you push a window past the edge, it opens on the other side.</b></p>

<p align="center">Free · Open source · No account · No cloud · No cables</p>

<p align="center"><img src="docs/demo.webp" alt="A browser window is pushed past the edge of a Mac screen and lands on the PC; then typing, copying, dragging a file and a live Windows game move between the two" width="860"></p>

## What it does

- **One mouse, one keyboard.** Push the pointer past the edge of the Mac's screen and it comes out on the PC. Shortcuts are translated: Cmd+C copies on both.
- **Fling windows across.** Drag a window past the edge. Browser tabs, documents, folders and VS Code projects reopen on the other computer, in the same spot.
- **Anything else goes live.** Apps the other computer can't open are streamed: you see and use the real window from there.
- **Copy here, paste there.** Text, images and files.
- **Drag files across** and drop them in any folder.
- **Hear your PC on your Mac.** One pair of headphones for both.

It works in both directions, over your own network, encrypted from end to end.

## Get it

You need a Mac with macOS 13 or later and a PC with Windows 10 (1903 or later) or 11, on the same network.

1. Download **Flingdesk.dmg** for the Mac and **Flingdesk.exe** for the PC from [Releases](../../releases).
2. Open it on both.
3. Both screens show the same number. Press **They Match** on each.

That's it: push the pointer past the edge.

<details>
<summary><b>This is a beta and isn't signed yet: how to open it</b></summary>

**Mac.** Drag Flingdesk to Applications and open it. macOS stops it the first time: go to System Settings > Privacy & Security, scroll down and press **Open Anyway**. Flingdesk then asks for *Accessibility* (to pass your mouse and keyboard on) and, only if you want live windows, *Screen Recording*. After an update macOS may ask for them again: remove Flingdesk from the list with the minus button, then add it back.

**Windows.** If SmartScreen appears, press **More info > Run anyway**. Flingdesk installs for you only, without administrator rights, or just runs.

Prefer to check first? The checksums are in the release, and you can [build it yourself](#build-it).
</details>

## Fast enough to forget

Measured on one MacBook Air and one Windows 11 PC on ordinary home Wi-Fi:

| | |
| --- | --- |
| Mouse, Mac to PC and back | about 5 ms, almost all of it Wi-Fi |
| Same, while copying a large file | about 7 ms |
| A live window, from the app to the other screen | about 12 ms |

Video uses the graphics card on both sides. While the pointer is on the PC, files give way to it. The Windows program is a 2.5 MB file.

## Private by design

Everything stays on your network: no server, no account, no telemetry. The two computers pair by showing the same number, like Bluetooth devices do, and every connection after that is encrypted. What password managers mark as secret is never sent, and neither are the addresses of private windows. More in [SECURITY.md](SECURITY.md).

## Good to know

- The mouse and keyboard are the Mac's. Use the PC's own whenever you like: Flingdesk steps aside.
- One Mac and one PC at a time.
- Set the same keyboard layout on both.
- Windows' administrator prompts and lock screen must be used from the PC.

The [guide](docs/guide.md) has every shortcut, every option and what to do when something doesn't work.

## Build it

On a Mac with [Homebrew](https://brew.sh):

```bash
brew install rustup mingw-w64
rustup toolchain install stable
rustup target add x86_64-pc-windows-gnu x86_64-apple-darwin aarch64-apple-darwin
./package.sh
```

The Mac and Windows programs end up in `dist/`. Want to help? Start from [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[GPL-3.0-or-later](LICENSE). The libraries it uses are listed in [THIRD-PARTY.txt](THIRD-PARTY.txt).

Mac is a trademark of Apple Inc., Windows of Microsoft Corporation. Flingdesk is not affiliated with either.
