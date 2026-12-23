# {{name}}

A desktop app built with [RattleKit](https://github.com/RONNCC/rattlekit) and
[Rattle](https://github.com/anthropics/rattle).

## Layout

```
{{name}}/
├── rattlekit.json        framework config
├── capabilities/       what the webview may call
├── ui/                 HTML/CSS/JS frontend
└── host/               Rust binary that opens the window and runs the commands
```

Commands run in the Rust `host/` binary. For linking an experimental Rattle
C ABI backend on Linux, see `examples/rattle-backend/` and `docs/ABI.md`.

## Develop

```sh
rattlekit dev
```

## Build

```sh
rattlekit build
```

## Host dependencies

The host pulls the RattleKit crates from git:

```toml
rattlekit = { git = "https://github.com/RONNCC/rattlekit", {{pin}} }
rattlekit-build = { git = "https://github.com/RONNCC/rattlekit", {{pin}} }
```

If you are developing the framework itself, point those at your checkout:

```toml
rattlekit = { path = "../../../../crates/rattlekit" }
rattlekit-build = { path = "../../../../crates/rattlekit-build" }
```

`../../../../` is the placeholder path from `host/` back to a RattleKit repo
root; adjust it to wherever your checkout lives.
