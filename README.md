# T3 Overlay

An always-on-top window for managing T3 Code agents while you play. It shows which agents are working, finished or waiting for you, and lets you reply, approve, answer questions and stop them.

It is a normal desktop window. It never reads the game, changes its files or sends it input.

![The agent list with plan limits, an approval request, the theme settings and the corner strip](docs/preview.png)

## Run it

You need Windows 10 or 11, [Git](https://git-scm.com/download/win) and [Rust](https://rustup.rs). If the Rust installer offers to install the Visual Studio C++ build tools, accept: Rust needs them to build on Windows.

```
git clone https://github.com/brandon-freehoffer/t3-code-overlay.git
cd t3-code-overlay
cargo run --release
```

The first build takes a few minutes. It creates `target\release\t3-overlay.exe`, which you can copy anywhere and start without Rust.

## Connect it

1. Start T3 Code, then the overlay.
2. In T3 Code, open **Settings → Sharing & access** and create a pairing link, or run `t3 pair`. Paste the link into the overlay. Links work once and expire after a few minutes.
3. Set WoW's display mode to **Fullscreen (Windowed)**, or windowed. Other windows can't appear over a game in exclusive fullscreen.

| | |
| --- | --- |
| Ctrl+Shift+Space | Open or close the panel. If the game is in front, it brings the panel forward first. Change it in Settings. |
| Esc | Close the panel and go back to the game |
| Enter / Shift+Enter | Send a reply / add a line |

Drag the panel by its top row to move it, and by its edges or corners to resize it.

The strip in the corner shows counts, and a short notice when an agent finishes, fails or needs you. Clicks go through it. While Settings is open you can drag it anywhere, and it stays there. Settings can also put it in a corner or turn it off. The tray icon also opens the panel and quits the app.

New requests ignore clicks for half a second, so a click meant for something else can't approve them.

## Themes

Pick Dark, Light or Custom in Settings. Custom starts from the theme you were using and lets you choose six colors: background, text and four status colors. The overlay mixes the rest from those, and adds contrast where a color would be too close to the background to read.

## Plan limits

Under the agent list, the panel shows how much of each provider plan is left and when it resets, for the providers T3 Code can read. The strip mentions a limit once 20% or less is left. If a provider asks for usage access, allow it in T3 Code.

## Good to know

- It connects to one T3 Code server, directly: this PC, your LAN or Tailscale. Servers reachable only through T3 Connect don't work.
- Secret and sign-in requests have to be answered in T3 Code.
- T3 Code doesn't document this connection as a public API, so a T3 Code update can break the overlay. It was built against 0.1.18.
- A pairing lasts 30 days. Then paste a new link. You can end it sooner in T3 Code under **Sharing & access**, where it is listed as "t3 pair" or by the link's name.

Settings are in `%APPDATA%\t3-overlay\settings.json`. The access token in it is encrypted for your Windows account.

## Work on it

`cargo test` runs the unit tests. `tests/live.rs` drives a real T3 Code server and is skipped unless its two environment variables are set.

- `src/client.rs`: pairing, the WebSocket connection and commands
- `src/model.rs`: turns T3 Code's data into agents, messages and requests
- `src/limits.rs`: turns provider status into plan limits
- `src/strip.rs`, `src/panel.rs`: the two windows
- `src/theme.rs`: colors, and the check that keeps them readable
- `src/platform.rs`: the Windows-only parts

## License

[MIT](LICENSE)
