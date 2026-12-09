"""Foreground server runner used by service definitions.

The server is working-directory relative, so this always ``chdir``s into the
install home. stdout/stderr go to ``mucli.log``; the child PID is recorded in
``server.pid`` so ``service stop`` can kill the process tree on Windows.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

from .paths import Paths
from .util import MuCliError


def run_foreground(paths: Paths) -> int:
    """Run ``server[.exe]`` in the foreground and return its exit code."""

    if not paths.binary.exists():
        raise MuCliError(
            "the server binary is missing at {0}; run 'mucli install' first".format(
                paths.binary
            )
        )
    try:
        paths.home.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        raise MuCliError("could not create {0}: {1}".format(paths.home, exc))

    os.chdir(str(paths.home))

    try:
        log = paths.log.open("ab", buffering=0)
    except OSError as exc:
        raise MuCliError("could not open {0}: {1}".format(paths.log, exc))

    process = None
    try:
        try:
            process = subprocess.Popen(
                [str(paths.binary)],
                cwd=str(paths.home),
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
            )
        except OSError as exc:
            raise MuCliError(
                "could not start {0}: {1}".format(paths.binary, exc)
            )

        try:
            paths.pid.write_text(str(process.pid), encoding="utf-8")
        except OSError:
            # The server still runs; only service stop's PID fallback is lost.
            pass

        try:
            return process.wait()
        except KeyboardInterrupt:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
            return 130
    finally:
        log.close()
        if process is not None:
            try:
                recorded = paths.pid.read_text(encoding="utf-8").strip()
                if recorded == str(process.pid):
                    paths.pid.unlink()
            except OSError:
                pass
