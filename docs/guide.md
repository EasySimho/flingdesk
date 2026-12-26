# Flingdesk guide

## Shortcuts

Hold **Control + Option + Command** and press:

| Key | What happens |
| --- | --- |
| M | Switch between the Mac and the PC |
| O | Reopen the active window on the other side |
| V | Show the active window live on the other side |
| A | PC sound on or off |

## Keyboard

| On the Mac's keyboard | On Windows |
| --- | --- |
| Left Command, Control | Ctrl |
| Right Command | Windows key |
| Option + letter, number or symbol | AltGr (`@`, `#`, `[`, `{`…) |
| Option + anything else, or a click | Alt |
| Command + Tab | Alt + Tab |
| Command + Q | Alt + F4 |
| Command + Space | Start |
| Command + Shift + 4 or 5 | Screenshot |
| Command + arrows | Start or end of line or document |
| Option + left or right | Previous or next word |

Flingdesk sends the position of the keys, so choose the same layout on both computers.

## Clipboard

Copy on one computer, paste on the other: plain text (up to 8 MB), images (up to 40 MB) and files (up to 2 GB). Copied files leave when you move to the other computer; if they take a while, a label next to the pointer shows the progress. Formatting isn't kept, and what password managers mark as secret isn't sent.

## Files

Drag files or folders past the edge without letting go, then drop them on the other computer. They land:

- in the folder under the pointer (Finder or File Explorer);
- on the Desktop, if you drop them there;
- in Downloads otherwise, and the folder opens.

They are always copies, and nothing is ever overwritten: you get `photo (2).jpg`. Esc cancels while dragging to Windows. Dropping straight into an app, such as an email, doesn't work yet: copy and paste instead.

## Windows

Drag a window by its title bar against the edge and **keep pushing**. The original is minimised only once it has opened on the other side.

| Window | What reopens |
| --- | --- |
| Browser on the Mac (Chrome, Brave, Edge, Vivaldi, Safari) | Every tab, starting from the active one (40 at most) |
| Browser on Windows (the same, plus Firefox) | The active tab |
| Document | A copy, in the `Flingdesk` folder of your user |
| Finder, File Explorer | The other computer's folder, read-only |
| VS Code, Cursor | The same project, if it's there too (same Git repository or same name) |
| Anything else | The window itself, live |

**Documents.** Save the copy and the edit goes back into the original; the previous version stays in `versions`, in Flingdesk's data folder. If both changed, you get a separate copy marked *(other computer)*. What travels is the file on disk: save before you push.

**Folders** stay readable while the two are connected. Windows refuses to copy files over 50 MB from there: drag them or copy and paste instead.

**Private windows** don't reopen: they are shown live, and their address isn't sent. Safari doesn't say which windows are private, so there it is. Logins and unsaved changes never travel. Programs and scripts arrive but never open by themselves.

## Live windows

The app keeps running on its own computer and you use it from the other.

- Close the view, or push it back, and the app returns to its own screen. It isn't closed.
- Resizing the view resizes the real window.
- Menus show only inside the window; the Mac's menu bar doesn't appear.
- Windows opened as administrator can be seen but not controlled.

## Sound

The PC's sound also plays on the Mac, through whatever output you're using there. To avoid hearing it twice, mute the PC: it keeps arriving at full volume. There is about a tenth of a second of delay, which covers Wi-Fi hiccups. Protected content, such as some streaming films, may stay silent.

## When something doesn't work

**The two don't find each other.** They must be on the same network, not a guest one. On the Mac, allow Flingdesk under Privacy & Security > Local Network, and incoming connections if the firewall asks. If the network blocks discovery, tell the PC where the Mac is (System Settings > Wi-Fi > Details):

```
Flingdesk.exe --mac 192.168.1.20
```

Use `--mac auto` to go back.

**The pointer stops at the edge.** Check the side in the menu: *The PC Is*. If a password field is active on the Mac, macOS hides the keyboard from every program: leave that field first.

**A live window doesn't start from the Mac.** Allow Flingdesk under Privacy & Security > Screen Recording and reopen it.

**A Windows app ignores the mouse.** It runs as administrator: run Flingdesk as administrator too, or use the PC's mouse. Games that read raw mouse movement may misbehave.

**Two Flingdesk in Task Manager.** Normal: the second one only makes sure the PC's pointer comes back whatever happens to the first.

The log is under *Help > Show Log* on the Mac and *Show log* on the PC. It has no window titles, web addresses or file contents, but an error may name a file: have a look before sharing it.

## Options

| Option | |
| --- | --- |
| `--side left\|right\|above\|below` | Mac: which side the PC is on |
| `--speed 1.0` | Mac: pointer speed on the PC, 0.1 to 10 |
| `--sound on\|off` | Mac: play the PC's sound |
| `--mac ADDRESS\|auto` | Windows: the Mac's address |
| `--install`, `--uninstall` | Windows: add or remove Flingdesk (`--uninstall --quiet` doesn't ask) |

They are remembered. On the Mac: `/Applications/Flingdesk.app/Contents/MacOS/Flingdesk --speed 1.2`.

## Where things are

| | Mac | Windows |
| --- | --- | --- |
| Settings, earlier versions of documents | `~/Library/Application Support/Flingdesk` | `%APPDATA%\Flingdesk` |
| Received documents | `~/Flingdesk` | `%USERPROFILE%\Flingdesk` |
| Log | `~/Library/Logs/Flingdesk.log` | `%APPDATA%\Flingdesk\log.txt` |

To remove Flingdesk: on Windows, Settings > Apps. On the Mac, quit it, move it to the Bin and delete the folders above.
