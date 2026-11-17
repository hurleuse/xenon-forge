#!/usr/bin/env python3
"""Deploy and launch an Xbox 360 title, or load a system module, through
xeedee. `--test` runs a title as a devkit test and `--probe` writes the
devkit resource pool (xex.bzl, `xbox360_devkit_test`)."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import errno
import json
import os
from pathlib import Path
import queue
import re
import shutil
import socket
import subprocess
import sys
import threading
import time

# Seconds that `xeedee ping` may take before the console counts as absent.
PING_SECONDS = 10
# Seconds that a console may take to answer again after `xeedee reboot`.
RESTART_SECONDS = 120
# Seconds that `xeedee pix-notify` may take to subscribe.
SUBSCRIBE_SECONDS = 30


def project_root(start: Path) -> Path:
    for directory in (start, *start.parents):
        if (directory / ".buckroot").is_file():
            return directory
    return start


def remote_directory(configured: str | None, xex: Path) -> str:
    root = configured or rf"DEVKIT:\{project_root(Path.cwd()).name}"
    root = root.replace("/", "\\").rstrip("\\")
    return root + "\\" + xex.stem


def remote_parts(path: str) -> tuple[str, list[str]]:
    drive, separator, rest = path.partition("\\")
    if not separator or not drive.endswith(":"):
        raise ValueError(
            f"remote directory {path!r} must be an Xbox drive path such as "
            r"DEVKIT:\project"
        )
    parts = [part for part in rest.split("\\") if part]
    if not parts:
        raise ValueError(f"remote directory {path!r} must be below the drive root")
    return drive, parts


# Module flag of a title in the XEX2 header.
XEX_MODULE_TITLE = 0x1
# XBDM `dbgextld name=NAME` loads DEVKIT:\DMEXT\NAME into the system process.
EXTENSION_DIRECTORY = r"DEVKIT:\DMEXT"


def is_title(xex: Path) -> bool:
    with xex.open("rb") as file:
        header = file.read(8)
    if len(header) < 8 or header[:4] != b"XEX2":
        raise ValueError(f"{xex} is not a XEX2 image")
    return int.from_bytes(header[4:8], "big") & XEX_MODULE_TITLE != 0


def load_module(tool: str, host: str, xex: Path) -> None:
    deploy(tool, host, EXTENSION_DIRECTORY, xex)
    # XBDM holds one extension. Loading it again only returns its handle,
    # and loading another fails, until the console restarts or
    # `dbgextld unload` frees it.
    subprocess.run(
        xeedee_command(tool, host, "raw", f"dbgextld name={xex.name}"),
        check=True,
    )


def resolve_tool(configured: str | None, name: str, fallback: str | None, setting: str) -> str:
    tool = configured or shutil.which(name) or fallback
    if not tool:
        raise SystemExit(
            f"run_title.py: no {name} for this host; add {setting} = PATH to the "
            "[xbox360] section of .buckconfig.local"
        )
    return tool


def xeedee_command(tool: str, host: str, *arguments: str) -> list[str]:
    return [tool, "--host", host, *arguments]


def make_remote_directories(tool: str, host: str, directory: str) -> None:
    drive, parts = remote_parts(directory)
    current = drive + "\\"
    for part in parts:
        current += part
        status = subprocess.run(
            xeedee_command(tool, host, "file", "stat", current),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        if status.returncode != 0:
            subprocess.run(
                xeedee_command(tool, host, "file", "mkdir", current),
                check=True,
            )
        current += "\\"


def deploy(tool: str, host: str, directory: str, xex: Path) -> str:
    make_remote_directories(tool, host, directory)
    remote = directory + "\\" + xex.name
    subprocess.run(
        xeedee_command(tool, host, "file", "put", os.fspath(xex), remote),
        check=True,
    )
    return remote


def launch(
    tool: str,
    host: str,
    directory: str,
    remote: str,
    title_arguments: list[str],
) -> None:
    command = xeedee_command(
        tool,
        host,
        "magicboot",
        "--title",
        remote,
        "--directory",
        directory,
    )
    command.extend(["--cmdline", subprocess.list2cmdline(title_arguments)])
    subprocess.run(command, check=True)


def listen_address(value: str) -> tuple[str, int]:
    if value.startswith("["):
        host, separator, port = value[1:].partition("]:")
    else:
        host, separator, port = value.rpartition(":")
    if not separator or not host:
        raise ValueError(f"debugger listen address {value!r} must be HOST:PORT")
    return host, int(port)


def port_is_bound(host: str, port: int) -> bool:
    for family, kind, protocol, _, address in socket.getaddrinfo(
        host, port, type=socket.SOCK_STREAM
    ):
        with socket.socket(family, kind, protocol) as listener:
            try:
                listener.bind(address)
            except OSError as error:
                if error.errno in (errno.EACCES, errno.EADDRINUSE):
                    return True
                raise
    return False


def forward_debugger_output(
    process: subprocess.Popen[str],
    ready: threading.Event,
    title_loaded: threading.Event,
) -> None:
    assert process.stdout is not None
    for line in process.stdout:
        sys.stdout.write(line)
        sys.stdout.flush()
        if "waiting for a GDB client on " in line:
            ready.set()
        if "stopped at the load of " in line:
            title_loaded.set()


def wait_for_debugger_event(
    process: subprocess.Popen[str],
    event: threading.Event,
    description: str,
    timeout: float = 30.0,
) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        status = process.poll()
        if status is not None:
            raise RuntimeError(
                f"openxbdm-kd exited before {description} (status {status})"
            )
        if event.wait(0.05):
            return
    raise RuntimeError(f"openxbdm-kd did not {description} within {timeout:g} seconds")


def terminate(process: subprocess.Popen[str]) -> None:
    if process.poll() is not None:
        return
    process.terminate()
    try:
        process.wait(timeout=3)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait()


def debug(
    kd_tool: str,
    kd_target: str | None,
    gdb: str | None,
    gdb_commands: Path | None,
    listen: str,
    registers: str,
    xbdm_tool: str,
    xbdm_host: str,
    directory: str,
    remote: str,
    title_arguments: list[str],
) -> int:
    host, port = listen_address(listen)
    if port_is_bound(host, port):
        raise RuntimeError(f"debugger listen address {listen} is already in use")

    kd_command = [kd_tool]
    if kd_target:
        kd_command.extend(["--target", kd_target])
    else:
        kd_command.append("--no-timeout")
    kd_command.extend(
        [
            "gdbserver",
            "--listen",
            listen,
            "--registers",
            registers,
            "--stop-on-load",
            remote.rsplit("\\", 1)[-1],
        ]
    )

    ready = threading.Event()
    title_loaded = threading.Event()
    server = subprocess.Popen(
        kd_command,
        stdout=subprocess.PIPE,
        text=True,
        bufsize=1,
    )
    output = threading.Thread(
        target=forward_debugger_output,
        args=(server, ready, title_loaded),
        daemon=True,
    )
    output.start()
    try:
        wait_for_debugger_event(server, ready, "become ready")
        launch(xbdm_tool, xbdm_host, directory, remote, title_arguments)
        wait_for_debugger_event(server, title_loaded, "stop at the title load")
        if gdb is None:
            print(f"Xbox 360 debugger ready at {listen}", flush=True)
            return server.wait()

        assert gdb_commands is not None
        architecture = "powerpc:common64" if registers == "64" else "powerpc:common"
        debugger = subprocess.run(
            [
                gdb,
                "-q",
                "-nx",
                "-ex",
                "set pagination off",
                "-ex",
                "set confirm off",
                "-ex",
                "set architecture " + architecture,
                "-ex",
                "set endian big",
                "-x",
                os.fspath(gdb_commands),
                "-ex",
                f"target remote {listen}",
            ],
            check=False,
        )
        return debugger.returncode
    finally:
        terminate(server)


def probe(arguments: argparse.Namespace) -> int:
    """Writes the `xbox360_devkit` resource pool: the kit, with an empty
    host when none is configured or it does not answer."""
    available = ""
    host = arguments.host
    if not host:
        print("run_title.py: no console_xbdm, devkit tests skip", file=sys.stderr)
    else:
        tool = resolve_tool(
            arguments.xbdm_tool, "xeedee", arguments.fallback_xbdm_tool, "xbdm_tool"
        )
        if console_answers(tool, host):
            available = host
        else:
            print(f"run_title.py: {host} does not answer, devkit tests skip", file=sys.stderr)
    print(json.dumps({"resources": [{"host": available}]}), flush=True)
    return 0


def console_answers(tool: str, host: str) -> bool:
    try:
        status = subprocess.run(
            xeedee_command(tool, host, "ping"),
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=PING_SECONDS,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return False
    return status.returncode == 0


def restart(tool: str, host: str) -> bool:
    """Reboots the console into its default title. False when it is not
    seen to go down and answer again."""
    subprocess.run(xeedee_command(tool, host, "reboot"), check=True)
    deadline = time.monotonic() + RESTART_SECONDS
    # XBDM acknowledges the reboot before it happens, so an answer only
    # counts after the console was seen not to answer.
    went_down = False
    while time.monotonic() < deadline:
        answers = console_answers(tool, host)
        if answers and went_down:
            return True
        went_down = went_down or not answers
        time.sleep(1)
    return False


# A line of `xeedee pix-notify`: `<time>ms [line] <notification>`.
NOTIFICATION = re.compile(r"\[line\] (.*)$")
# Debug output arrives in pieces; the piece flagged `lf` ends a line.
DEBUG_STRING = re.compile(r"^debugstr thread=(\S+) (lf )?string=(.*)$")
MODULE_EVENT = re.compile(r'^(modload|modunload) name="([^"]+)"')


@dataclass
class Outcome:
    status: str
    message: str


def read_lines(process: subprocess.Popen[str], lines: queue.Queue[str | None]) -> None:
    assert process.stdout is not None
    for line in process.stdout:
        lines.put(line.rstrip("\n"))
    lines.put(None)


def next_line(lines: queue.Queue[str | None], deadline: float) -> str:
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError
    try:
        line = lines.get(timeout=remaining)
    except queue.Empty as error:
        raise TimeoutError from error
    if line is None:
        raise RuntimeError("xeedee pix-notify ended")
    return line


def subscribed(lines: queue.Queue[str | None]) -> bool:
    deadline = time.monotonic() + SUBSCRIBE_SECONDS
    try:
        while "subscribed" not in next_line(lines, deadline):
            pass
    except TimeoutError:
        return False
    return True


def follow_title(
    lines: queue.Queue[str | None],
    image: str,
    ready: str,
    failure_prefixes: list[str],
    deadline: float,
) -> Outcome:
    """Follows the debug output of `image` from its load until `ready`."""
    loaded = False
    pieces: dict[str, str] = {}
    failures: list[str] = []
    while True:
        try:
            line = next_line(lines, deadline)
        except TimeoutError:
            awaited = f"line {ready!r}" if loaded else f"load of {image}"
            return Outcome("FAIL", f"no {awaited} before the time limit")
        notification = NOTIFICATION.search(line)
        if notification is None:
            continue
        event = notification.group(1)

        module = MODULE_EVENT.match(event)
        if module is not None and module.group(2).lower() == image.lower():
            if module.group(1) == "modload":
                loaded = True
                continue
            return Outcome("FAIL", f"the title ended before {ready!r}")
        if not loaded:
            continue
        if event.startswith("exception"):
            return Outcome("FAIL", event)

        debug = DEBUG_STRING.match(event)
        if debug is None:
            continue
        thread, complete, text = debug.groups()
        text = pieces.pop(thread, "") + text
        if not complete:
            pieces[thread] = text
            continue
        print(text, flush=True)
        if text == ready:
            if failures:
                return Outcome("FAIL", "; ".join(failures))
            return Outcome("PASS", "")
        if any(text.startswith(prefix) for prefix in failure_prefixes):
            failures.append(text)


def run_test(
    tool: str,
    host: str,
    directory: str,
    xex: Path,
    title_arguments: list[str],
    ready: str,
    failure_prefixes: list[str],
    timeout: float,
    reboot: bool,
) -> Outcome:
    remote = deploy(tool, host, directory, xex)
    listener = subprocess.Popen(
        xeedee_command(tool, host, "pix-notify"),
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        bufsize=1,
    )
    lines: queue.Queue[str | None] = queue.Queue()
    threading.Thread(target=read_lines, args=(listener, lines), daemon=True).start()
    outcome = Outcome("FAIL", "the notification channel did not open")
    try:
        if subscribed(lines):
            launch(tool, host, directory, remote, title_arguments)
            outcome = follow_title(
                lines, xex.name, ready, failure_prefixes, time.monotonic() + timeout
            )
    except (OSError, subprocess.SubprocessError, RuntimeError) as error:
        outcome = Outcome("FAIL", str(error))
    finally:
        terminate(listener)

    # A title that does not end by itself, or that failed, would keep the
    # console from the next test.
    if (reboot or outcome.status != "PASS") and not restart(tool, host):
        restarted = f"{host} did not answer within {RESTART_SECONDS} seconds of a reboot"
        message = "; ".join(part for part in (outcome.message, restarted) if part)
        outcome = Outcome("FAIL", message)
    return outcome


def parse_arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", help="XBDM console host from xbox360.console_xbdm")
    parser.add_argument("--xbdm-tool")
    parser.add_argument("--fallback-xbdm-tool")
    parser.add_argument("--directory")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--debug", action="store_true")
    mode.add_argument("--debug-server", action="store_true")
    mode.add_argument("--probe", action="store_true", help="write the devkit resource pool")
    mode.add_argument("--test", action="store_true", help="run the title as a devkit test")
    parser.add_argument("--kd-tool")
    parser.add_argument("--fallback-kd-tool")
    parser.add_argument("--kd-target")
    parser.add_argument("--gdb", default="gdb")
    parser.add_argument("--gdb-commands", type=Path)
    parser.add_argument("--listen", default="127.0.0.1:2159")
    parser.add_argument("--registers", choices=("32", "ilp32", "64"), default="32")
    parser.add_argument("--ready", help="the debug output line that passes a test")
    parser.add_argument("--failure-prefix", action="append", default=[])
    parser.add_argument("--title-argument", action="append", default=[])
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--reboot", action="store_true")
    parser.add_argument("xex", type=Path, nargs="?")
    parser.add_argument("title_arguments", nargs=argparse.REMAINDER)
    return parser.parse_args()


def main() -> int:
    arguments = parse_arguments()
    if arguments.probe:
        return probe(arguments)
    if arguments.xex is None:
        raise SystemExit("run_title.py: no XEX given")
    if arguments.test:
        # The test runner appends the case name, so the title gets only
        # `--title-argument` values. The kit comes from the local resource.
        name = " ".join(arguments.title_arguments) or arguments.xex.stem
        host = os.environ.get("XBOX360_DEVKIT", "")
        if not host:
            print(f"RESULT SKIP {name}: no development kit answered", flush=True)
            return 0
        if arguments.ready is None:
            raise SystemExit("run_title.py: --test requires --ready")
        outcome = run_test(
            resolve_tool(
                arguments.xbdm_tool, "xeedee", arguments.fallback_xbdm_tool, "xbdm_tool"
            ),
            host,
            remote_directory(arguments.directory, arguments.xex),
            arguments.xex,
            arguments.title_argument,
            arguments.ready,
            arguments.failure_prefix,
            arguments.timeout,
            arguments.reboot,
        )
        message = f": {outcome.message}" if outcome.message else ""
        print(f"RESULT {outcome.status} {name}{message}", flush=True)
        return 0 if outcome.status == "PASS" else 1

    if not arguments.host:
        raise SystemExit(
            "run_title.py: no console configured; add console_xbdm = HOST to the "
            "[xbox360] section of .buckconfig.local"
        )
    if arguments.debug and arguments.gdb_commands is None:
        raise SystemExit("run_title.py: --debug requires --gdb-commands")

    xbdm_tool = resolve_tool(
        arguments.xbdm_tool, "xeedee", arguments.fallback_xbdm_tool, "xbdm_tool"
    )
    if not is_title(arguments.xex):
        if arguments.debug or arguments.debug_server or arguments.title_arguments:
            raise SystemExit(
                "run_title.py: a system module takes no arguments and has no debug flavor"
            )
        load_module(xbdm_tool, arguments.host, arguments.xex)
        return 0
    if arguments.debug or arguments.debug_server:
        kd_tool = resolve_tool(
            arguments.kd_tool, "openxbdm-kd", arguments.fallback_kd_tool, "kd_tool"
        )
        print("starting Xbox 360 debugger", flush=True)

    directory = remote_directory(arguments.directory, arguments.xex)
    remote = deploy(xbdm_tool, arguments.host, directory, arguments.xex)
    if not (arguments.debug or arguments.debug_server):
        launch(
            xbdm_tool,
            arguments.host,
            directory,
            remote,
            arguments.title_arguments,
        )
        return 0
    return debug(
        kd_tool,
        arguments.kd_target,
        None if arguments.debug_server else arguments.gdb,
        arguments.gdb_commands,
        arguments.listen,
        arguments.registers,
        xbdm_tool,
        arguments.host,
        directory,
        remote,
        arguments.title_arguments,
    )


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, subprocess.SubprocessError, RuntimeError, ValueError) as error:
        raise SystemExit(f"run_title.py: {error}") from error
