"""Command line interface (argparse subcommands, no third-party deps)."""

from __future__ import annotations

import argparse
import sys
from typing import List, Optional

from . import __version__, autoupdate, config, install, service, status, update
from . import server as server_runner
from .paths import make_paths, resolve_home
from .util import EXIT_OK, MuCliError, print_json


def _add_home(parser: argparse.ArgumentParser) -> None:
    parser.add_argument(
        "--home",
        metavar="DIR",
        default=argparse.SUPPRESS,
        help=argparse.SUPPRESS,
    )


def _add_channel(parser: argparse.ArgumentParser) -> None:
    parser.add_argument(
        "--channel",
        choices=("stable", "dev"),
        default=None,
        help="release channel (default: stable, or the installed channel for update)",
    )


def build_parser() -> argparse.ArgumentParser:
    """Build the full argument parser (also used by the CLI smoke tests)."""

    parser = argparse.ArgumentParser(
        prog="mucli",
        description=(
            "Install, update, configure and run the tamuco server as a user "
            "service. Server builds come from GitHub releases "
            "(nesquikcode/tamuco)."
        ),
        epilog=(
            "Exit codes: 0 ok, 1 runtime error, 2 usage, 3 network/feed, "
            "4 checksum/asset, 5 unsupported platform, 10 update available."
        ),
    )
    parser.add_argument(
        "--home",
        metavar="DIR",
        default=None,
        help="install home (default: platform data dir; also MUCLI_HOME)",
    )
    parser.add_argument(
        "--version",
        action="version",
        version="mucli {0}".format(__version__),
    )
    sub = parser.add_subparsers(dest="command", metavar="COMMAND")

    version = sub.add_parser("version", help="print the mucli version")
    version.set_defaults(func=_cmd_version)

    install_parser = sub.add_parser(
        "install", help="download, verify and install the server"
    )
    install_parser.add_argument("--version", dest="tag", metavar="TAG", default=None)
    _add_channel(install_parser)
    install_parser.add_argument(
        "--force", action="store_true", help="reinstall; keep the old binary as .prev"
    )
    install_parser.add_argument(
        "--no-config", action="store_true", help="do not create a default server config"
    )
    _add_home(install_parser)
    install_parser.set_defaults(func=_cmd_install)

    update_parser = sub.add_parser("update", help="check for or install an update")
    update_parser.add_argument(
        "--check", action="store_true", help="only report; exit 10 if an update exists"
    )
    _add_channel(update_parser)
    update_parser.add_argument("--version", dest="tag", metavar="TAG", default=None)
    restart_group = update_parser.add_mutually_exclusive_group()
    restart_group.add_argument(
        "--restart", action="store_true", help="restart the service after updating"
    )
    restart_group.add_argument(
        "--no-restart", action="store_true", help="never restart the service"
    )
    update_parser.add_argument(
        "--quiet", action="store_true", help="suppress success output (schedulers)"
    )
    _add_home(update_parser)
    update_parser.set_defaults(func=_cmd_update)

    rollback_parser = sub.add_parser(
        "rollback", help="restore the previous server binary"
    )
    _add_home(rollback_parser)
    rollback_parser.set_defaults(func=_cmd_rollback)

    config_parser = sub.add_parser("config", help="read or edit remuco-server.config")
    _add_home(config_parser)
    config_sub = config_parser.add_subparsers(dest="config_command", metavar="ACTION")
    config_init = config_sub.add_parser("init", help="write the default config")
    config_init.add_argument("--force", action="store_true", help="overwrite")
    _add_home(config_init)
    config_init.set_defaults(func=_cmd_config_init)
    config_show = config_sub.add_parser("show", help="print the whole config")
    _add_home(config_show)
    config_show.set_defaults(func=_cmd_config_show)
    config_get = config_sub.add_parser("get", help="print one config key")
    config_get.add_argument("key")
    _add_home(config_get)
    config_get.set_defaults(func=_cmd_config_get)
    config_set = config_sub.add_parser("set", help="set one config key")
    config_set.add_argument("key")
    config_set.add_argument("value")
    _add_home(config_set)
    config_set.set_defaults(func=_cmd_config_set)
    config_path = config_sub.add_parser("path", help="print the config path")
    _add_home(config_path)
    config_path.set_defaults(func=_cmd_config_path)

    service_parser = sub.add_parser("service", help="manage the user service")
    _add_home(service_parser)
    service_sub = service_parser.add_subparsers(dest="service_command", metavar="ACTION")
    service_install = service_sub.add_parser("install", help="install the service")
    service_install.add_argument(
        "--now", action="store_true", help="enable and start it immediately"
    )
    _add_home(service_install)
    service_install.set_defaults(func=_cmd_service_install)
    for name in ("uninstall", "enable", "disable", "start", "stop", "restart", "status"):
        command = service_sub.add_parser(name, help="{0} the service".format(name))
        _add_home(command)
        command.set_defaults(func=_make_service_command(name))
    service_logs = service_sub.add_parser("logs", help="tail mucli.log")
    service_logs.add_argument(
        "--lines", type=int, default=50, metavar="N", help="lines to print (default 50)"
    )
    service_logs.add_argument(
        "-f", "--follow", action="store_true", help="keep following the log"
    )
    _add_home(service_logs)
    service_logs.set_defaults(func=_cmd_service_logs)

    autoupdate_parser = sub.add_parser(
        "autoupdate", help="schedule 'mucli update'"
    )
    _add_home(autoupdate_parser)
    autoupdate_sub = autoupdate_parser.add_subparsers(
        dest="autoupdate_command", metavar="ACTION"
    )
    autoupdate_enable = autoupdate_sub.add_parser("enable", help="install/refresh schedule")
    autoupdate_enable.add_argument(
        "--interval", default=autoupdate.DEFAULT_INTERVAL, metavar="DURATION",
        help="e.g. 30m, 6h, 1d (default 6h)",
    )
    _add_channel(autoupdate_enable)
    autoupdate_enable.add_argument(
        "--restart",
        action="store_true",
        help="accepted for symmetry; scheduled updates always restart the service",
    )
    _add_home(autoupdate_enable)
    autoupdate_enable.set_defaults(func=_cmd_autoupdate_enable)
    autoupdate_disable = autoupdate_sub.add_parser("disable", help="disable/remove schedule")
    _add_home(autoupdate_disable)
    autoupdate_disable.set_defaults(func=_cmd_autoupdate_disable)
    autoupdate_status = autoupdate_sub.add_parser("status", help="show schedule state")
    _add_home(autoupdate_status)
    autoupdate_status.set_defaults(func=_cmd_autoupdate_status)

    server_parser = sub.add_parser("server", help="foreground server runner")
    _add_home(server_parser)
    server_sub = server_parser.add_subparsers(dest="server_command", metavar="ACTION")
    server_run = server_sub.add_parser(
        "run", help="run the server in the foreground (used by service units)"
    )
    _add_home(server_run)
    server_run.set_defaults(func=_cmd_server_run)

    status_parser = sub.add_parser("status", help="print a one-screen summary")
    _add_home(status_parser)
    status_parser.set_defaults(func=_cmd_status)

    return parser


def _paths(args: argparse.Namespace, create: bool = True):
    home = resolve_home(getattr(args, "home", None), create=create)
    return make_paths(home), home


def _cmd_version(args: argparse.Namespace) -> int:
    print("mucli {0}".format(__version__))
    return EXIT_OK


def _cmd_install(args: argparse.Namespace) -> int:
    paths, home = _paths(args)
    return install.install(
        home,
        version=args.tag,
        channel=args.channel or "stable",
        force=args.force,
        no_config=args.no_config,
    )


def _cmd_update(args: argparse.Namespace) -> int:
    _, home = _paths(args)
    return update.update(
        home,
        check=args.check,
        channel=args.channel,
        version=args.tag,
        restart=args.restart,
        no_restart=args.no_restart,
        quiet=args.quiet,
    )


def _cmd_rollback(args: argparse.Namespace) -> int:
    _, home = _paths(args)
    return update.rollback(home)


def _cmd_config_init(args: argparse.Namespace) -> int:
    paths, _ = _paths(args)
    config.init(paths, force=args.force)
    print("wrote {0}".format(paths.config))
    return EXIT_OK


def _cmd_config_show(args: argparse.Namespace) -> int:
    paths, _ = _paths(args, create=False)
    print_json(config.show(paths))
    return EXIT_OK


def _cmd_config_get(args: argparse.Namespace) -> int:
    paths, _ = _paths(args, create=False)
    value = config.get_key(paths, args.key)
    if isinstance(value, (dict, list)):
        print_json(value)
    else:
        print(value)
    return EXIT_OK


def _cmd_config_set(args: argparse.Namespace) -> int:
    paths, _ = _paths(args)
    result = config.set_key(paths, args.key, args.value)
    print("{0} = {1}".format(args.key, result[args.key]))
    return EXIT_OK


def _cmd_config_path(args: argparse.Namespace) -> int:
    paths, _ = _paths(args, create=False)
    print(paths.config)
    return EXIT_OK


def _cmd_service_install(args: argparse.Namespace) -> int:
    paths, _ = _paths(args)
    return service.install(paths, now=args.now)


def _make_service_command(action: str):
    def handler(args: argparse.Namespace) -> int:
        paths, _ = _paths(args, create=action not in ("status", "logs"))
        return service.manage(action, paths)

    return handler


def _cmd_service_logs(args: argparse.Namespace) -> int:
    paths, _ = _paths(args, create=False)
    return service.manage(
        "logs", paths, lines=args.lines, follow=args.follow
    )


def _cmd_autoupdate_enable(args: argparse.Namespace) -> int:
    paths, _ = _paths(args)
    return autoupdate.enable(paths, interval=args.interval, channel=args.channel)


def _cmd_autoupdate_disable(args: argparse.Namespace) -> int:
    paths, _ = _paths(args)
    return autoupdate.disable(paths)


def _cmd_autoupdate_status(args: argparse.Namespace) -> int:
    paths, _ = _paths(args, create=False)
    return autoupdate.status(paths)


def _cmd_server_run(args: argparse.Namespace) -> int:
    paths, _ = _paths(args)
    return server_runner.run_foreground(paths)


def _cmd_status(args: argparse.Namespace) -> int:
    paths, _ = _paths(args, create=False)
    rows = status.collect(paths)
    status.print_status(rows)
    return EXIT_OK


def main(argv: Optional[List[str]] = None) -> int:
    """Run the CLI and return the process exit code."""

    parser = build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as exc:
        code = exc.code
        return code if isinstance(code, int) else 0

    if not getattr(args, "command", None):
        parser.print_help()
        return 2
    if not hasattr(args, "func"):
        parser.print_help()
        return 2

    try:
        return int(args.func(args))
    except MuCliError as exc:
        print("error: {0}".format(exc), file=sys.stderr)
        return exc.exit_code
    except KeyboardInterrupt:
        return 130
    except BrokenPipeError:
        return EXIT_OK


if __name__ == "__main__":  # pragma: no cover
    sys.exit(main())
