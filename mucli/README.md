# mucli

`mucli` installs, updates, configures and runs the **tamuco server** as a user
service. It downloads the server binary from GitHub releases, verifies its
SHA-256 against the release's `SHA256SUMS.txt`, runs it from a single install
home, and manages either a systemd user unit (Linux) or a Scheduled Task
(Windows).

* Pure Python, standard library only, Python 3.9+.
* Console script: `mucli`.
* PyPI distribution: **`mucli-cli`** — the `mucli` project name is already used
  by an unrelated Milvus client, so install the distribution name.
* No root: only *user* services are managed.

## Install

```bash
pipx install mucli-cli
# or
python -m pip install --user mucli-cli
```

The server itself is downloaded by `mucli install`; there is no server build
for macOS, Linux ARM or Windows ARM.

## Quick start

```bash
mucli install                  # newest stable server release
mucli config set host 0.0.0.0  # or keep the default
mucli config set port 8080
mucli service install --now    # systemd user unit / Scheduled Task, started now
mucli status
```

Logs:

```bash
mucli service logs --lines 100
mucli service logs -f
```

The server runs with the install home as its working directory, because all of
its files are CWD-relative (`remuco-server.config`, `remuco-server.data`,
`remuco-server.key`, `files/`, `plugins/`).

## Commands

| Command | What it does |
| --- | --- |
| `mucli version` | Print the CLI version. |
| `mucli install [--version TAG] [--channel stable\|dev] [--force] [--no-config]` | Resolve/download/verify/install the server. |
| `mucli update [--check] [--channel ...] [--version TAG] [--restart\|--no-restart] [--quiet]` | Update the server; `--check` exits 10 when newer. |
| `mucli rollback` | Swap `server[.exe].prev` back and update metadata. |
| `mucli config init\|show\|get KEY\|set KEY VALUE\|path` | Edit `remuco-server.config`. |
| `mucli service install [--now] \| uninstall \| enable \| disable \| start \| stop \| restart \| status \| logs [-f]` | Manage the user service. |
| `mucli autoupdate enable [--interval 6h] [--channel ...] \| disable \| status` | Schedule `mucli update --quiet --restart`. |
| `mucli server run` | Foreground runner used by the service definitions. |
| `mucli status` | Read-only summary: home, tag/latest, config, service, health. |

Global options: `--home DIR` and the `MUCLI_HOME` environment variable. The flag
wins over the environment. `--home` also works after a subcommand
(`mucli install --home D:\tamuco-server`).

### Install behavior

* Platform support is checked first. Only `Windows/x86_64` (`server.exe`) and
  `Linux/x86_64` (`server`) assets exist.
* The release is resolved from the public feed
  `https://github.com/nesquikcode/tamuco/releases.atom`: `stable` takes the
  first `v*` entry; `dev` takes the first entry overall.
* `SHA256SUMS.txt` for the same tag is downloaded first. A missing or
  mismatched checksum fails hard (exit code 4); nothing is installed.
* The binary is written to `server[.exe].download`, marked executable (`0755`
  on POSIX), then moved into place with an atomic `os.replace`.
* Re-running `install` without `--force` is a no-op with a message. Requesting
  a different tag without `--force` is refused. `--force` keeps the previous
  binary as `server[.exe].prev`.
* `mucli.json` records `schema`, `tag`, `asset`, `sha256`, `channel` and
  `installed_at`; a rollback snapshot is kept under `previous`.

## Update and auto-update

```bash
mucli update --check        # prints installed/latest, exit 10 if available
mucli update                # download, verify, replace; restart the service if running
mucli update --no-restart   # replace without restarting (Windows service is stopped)
mucli rollback              # restore the previous binary
```

* On Windows a running service is stopped before the replacement (Windows
  cannot overwrite a running exe) and restarted afterwards when it was running
  or `--restart` was passed.
* On Linux a running binary can be replaced in place. If the managed service
  was running it is restarted so the new binary takes effect; `--no-restart`
  leaves it running old code until the next restart.
* The old binary is restored automatically if the final replacement fails.

### Auto-update schedule

```bash
mucli autoupdate enable --interval 6h --channel stable
mucli autoupdate status
mucli autoupdate disable
```

Linux creates a systemd user pair:

* `~/.config/systemd/user/mucli-update.service` — `Type=oneshot`,
  `ExecStart=<python> -m mucli update --quiet --restart`
* `~/.config/systemd/user/mucli-update.timer` — `OnBootSec=5min`,
  `OnUnitActiveSec=<interval>`

and runs `systemctl --user enable --now mucli-update.timer`. `enable` rewrites
the units and refreshes the timer, so it is idempotent.

Windows creates the `mucli-update` Scheduled Task. Task Scheduler cannot
express arbitrary intervals, so mucli chooses valid arguments:

| Interval | `schtasks /SC` |
| --- | --- |
| 30m | `MINUTE /MO 30` |
| 6h | `HOURLY /MO 6` (whole hours, < 24) |
| 90m | `MINUTE /MO 90` |
| 1d or more | `DAILY /MO <days> /ST 03:00` |

Hosts without a scheduler (macOS, Linux without systemd) get a clear
unsupported error (exit 5).

## Paths

| Platform | Default home |
| --- | --- |
| Windows | `%LOCALAPPDATA%\mucli\server` |
| Linux | `$XDG_DATA_HOME/mucli/server`, else `~/.local/share/mucli/server` |
| macOS | `~/Library/Application Support/mucli/server` (home only; server unsupported) |

Inside the home:

| Path | Purpose |
| --- | --- |
| `server` / `server.exe` | Installed server binary. |
| `server[.exe].prev` | Previous binary for `rollback`. |
| `mucli.json` | Install metadata. |
| `remuco-server.config` | Server config (plain JSON, no secrets). |
| `remuco-server.data` | Server data (encrypted by the server). |
| `remuco-server.key` | Noise static key + challenge secret (keep private). |
| `remuco-server.master` | Legacy master-key fallback; the server prefers the OS keystore. |
| `files/` | Attachment blobs. |
| `plugins/` | Native plugins. |
| `mucli.log` | stdout/stderr of the server runner. |
| `server.pid` | Child PID while a service runner is active. |

## Configuration

`mucli config` only edits `<home>/remuco-server.config`. Keys:

* `host` — non-empty string, default `0.0.0.0`
* `port` — integer `1..65535`, default `8080`
* `plugins_dir` — non-empty string, default `plugins`; relative paths are kept
  relative because the server resolves them against its working directory.

Unknown JSON keys are preserved. Writes are validated, then written to a
same-directory temporary file, fsynced and atomically replaced. `init` refuses
to overwrite without `--force`.

```bash
mucli config show
mucli config get port
mucli config set port 9000
mucli config path
```

## Services

### Linux (systemd user)

`mucli service install --now` writes
`~/.config/systemd/user/mucli-server.service`, runs `daemon-reload`, enables it
for login, and starts it. The unit:

* runs `<sys.executable> -m mucli server run` with `WorkingDirectory=<home>`;
* `Restart=on-failure`, `RestartSec=5`;
* `WantedBy=default.target`.

The installer also best-effort runs `loginctl enable-linger $USER` so the
service can start before login. Failure is only a warning: without lingering,
systemd may start the user manager only after the next login.

If systemd is unavailable, mucli falls back to a detached process tracked by
`server.pid`; enable/disable auto-start are then unavailable and reported as
such. system-wide units and `sudo` are out of scope for v1.

### Windows (Scheduled Task)

`mucli service install` creates the `mucli-server` task for the current user:

```
schtasks /Create /TN mucli-server /TR "\"<python>\" -m mucli server run" \
    /SC ONLOGON /RL LIMITED /F
```

`--now` also runs the task. Enable/disable use `schtasks /Change /ENABLE` and
`/DISABLE`; delete uses `/Delete`. The runner changes into the install home, so
Task Scheduler's default working directory (`System32`) does not matter.

Stopping is deliberately belt-and-braces: `schtasks /End` **and**, when
`server.pid` points at a live process, `taskkill /PID <pid> /T /F`. This avoids
orphaning the server when a task hides its child process.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Success, or already up to date |
| 1 | Runtime error (not installed, service/config failure) |
| 2 | Usage error |
| 3 | Network or release-feed error |
| 4 | Missing/checksum-failed asset |
| 5 | Unsupported platform (macOS/ARM/no scheduler) |
| 10 | `mucli update --check`: an update is available |

Expected failures print `error: ...` without a traceback.

## Security notes

* TLS certificate verification is the Python default and is never disabled.
* Every asset requires a matching checksum from the same release; the file is
  hashed while streaming and only moved into place after verification.
* Downloads are capped at 256 MiB; redirects are followed by `urllib`.
* No secrets are logged. The server config contains no secrets; the master key
  stays with the server and the OS keystore. `mucli` never reads
  `remuco-server.master` or `remuco-server.key`.
* Subprocesses always use argument lists, never `shell=True`.
* The service runs as the current user; no root is requested.

## Limitations

* Server builds exist only for **Linux x86_64** and **Windows x86_64**. macOS
  and ARM hosts are rejected with exit 5; there is no pretend service.
* Only per-user services are supported in v1. No system units, no `sudo`.
* PyPI distribution name is **`mucli-cli`**; the import package and script are
  `mucli`.
* The server has no CLI flags; mucli only sets the working directory, so the
  server always uses its default file names inside the install home.
* Auto-update granularity follows systemd/schtasks: Task Scheduler cannot do
  seconds or non-whole-minute intervals, so such intervals are rejected.
