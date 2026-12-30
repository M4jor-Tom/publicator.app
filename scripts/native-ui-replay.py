#!/usr/bin/env python3
"""Unattended native acceptance replay of the Iced UI.

Runs the `ui_acceptance` example's fixture scenarios on a private Xvfb display, drives the real
window with xdotool and asserts what a user could observe: the persisted publications.json, the
fixtures' fake-call logs (loopback HTTP, publish worker, URL opener), files on disk and pixel
probes of window captures. Only disposable fixture roots and injected loopback fakes are used:
no Art data, credentials, login profile or live publisher. Every launch, input, wait, exit and
cleanup is bounded; a failing story keeps its capture, JSON, logs and PID list under the
printed temporary directory (outside Git).

usage: scripts/native-ui-replay.py [--binary PATH] [--keep] [STORY ...]
Without --binary it builds `cargo build --release --example ui_acceptance --features desktop`
first: an unoptimized build spends seconds rasterizing each new glyph on the UI thread, which
leaves the window unresponsive to input for tens of seconds.
"""
import argparse
import base64
import ctypes
import datetime
import fcntl
import hashlib
import json
import os
import re
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import zoneinfo
from pathlib import Path

WAIT = 30.0  # default bound, in seconds, for any wait on the app
STORY_BUDGET = 900  # hard bound for one story, including its launches and exits
CONTROL = (0xE9, 0xE9, 0xED)  # browser-grey buttons, pick lists and checked boxes
CONTROL_PRESSED = (0xD0, 0xD0, 0xD7)  # active tab or choice; hovered pick list
HOVER = (0xC7, 0xC7, 0xD9)  # hovered button, checkbox or scrollbar thumb
PAGE = (0x1A, 0x1A, 0x1A)  # page background, as in the gutters between cards
CARD = (0x2A, 0x2A, 0x2A)  # workflow and Calendar cards
HEADER = (0x11, 0x11, 0x11)  # header and footer bars
WHITE = (0xFF, 0xFF, 0xFF)  # text inputs and editors
INK = (0xEE, 0xEE, 0xEE)  # page and viewer text
NOTICE = (0xFF, 0xF3, 0xCD)  # amber confirmation banners and nearest prompts
WARNING = (0xE0, 0xA8, 0x00)
ERROR = (0xFF, 0x90, 0x90)  # failures; a Calendar card's missing (D-) or failed (AIx) badge
ACCENT = (0x88, 0xAA, 0xCC)
MUTED = (0x88, 0x88, 0x88)
DAY = (0x22, 0x22, 0x22)
TODAY = (0x4C, 0xAF, 0x50)  # the current month's heading; today's outline
CARD_HOVER = (0x33, 0x33, 0x33)  # a hovered Calendar card
FRAME = (0x21, 0x96, 0xF3)  # a Calendar card's sent (solid) or pending (dashed) frame
SELECTED = (0xF0,) * 3
PANEL = (0x24, 0x24, 0x24)  # the Calendar's side panel
MOVED = (0xC0, 0x6C, 0xFF)  # the outline of a Calendar card the last move placed differently
DROP_FILL = (0x20, 0x3C, 0x40)  # during a drag: a day or free place the card can drop on
DROP_OVER = (0x2E, 0x66, 0x70)  # during a drag: the drop target under the pointer
PROMPT_EXACT = (0xEE, 0xF4, 0xEE)
PROMPT_TEXT = (0xF7, 0xF7, 0xF7)  # a prompt panel's text lines
RAIL = (0x32, 0x32, 0x32)  # scrollbar rail; also an unchecked checkbox
THUMB = (0x4C, 0x4C, 0x4C)
PUBLISH_READY = (0x26, 0x69, 0x62)
PUBLISH_HOVER = (0x33, 0x7d, 0x75)
PUBLISH_DISABLED = (0x38, 0x52, 0x4f)
BOARD_RULE = (0x45, 0x4e, 0x4d)
PARIS = zoneinfo.ZoneInfo("Europe/Paris")
KIRITIMATI = zoneinfo.ZoneInfo("Pacific/Kiritimati")


class Failure(Exception):
    pass


def is_delivered(row):
    """Mirrors model::has_delivery_success: any apparition is published_or_scheduled."""
    return any(app.get("state") == "published_or_scheduled" for app in row.get("apparitions", []))


def needs_generation(row):
    """Mirrors model::needs_generation: undelivered with a blank title or description."""
    return not is_delivered(row) and not (row.get("title", "").strip() and row.get("description", "").strip())


def check(condition, message):
    if not condition:
        raise Failure(message)


def wait_until(predicate, what, timeout=WAIT):
    """Poll until predicate() is truthy; a Failure it raises counts as "not yet"."""
    deadline = time.monotonic() + timeout
    last = None
    while True:
        try:
            value = predicate()
            if value:
                return value
        except Failure as failure:
            last = failure
        if time.monotonic() > deadline:
            detail = f" (last: {last})" if last else ""
            raise Failure(f"timed out after {timeout:.0f}s waiting for {what}{detail}")
        time.sleep(0.1)


def stays(predicate, what, seconds=2.0):
    """Bounded absence check: predicate stays true for `seconds`."""
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        check(predicate(), f"{what} changed")
        time.sleep(0.1)


def tool(*args, timeout=15, **kwargs):
    return subprocess.run([str(arg) for arg in args], check=True, timeout=timeout,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, **kwargs).stdout


# Captures -----------------------------------------------------------------------------------
class Image:
    """A raw RGB window capture with pixel probes and colour-region search."""

    def __init__(self, width, height, data):
        self.w, self.h, self.data = width, height, data
        self.cards = {}  # region -> card boxes: see cards(); "board" -> board()

    def px(self, x, y):
        offset = (y * self.w + x) * 3
        return tuple(self.data[offset:offset + 3])

    def save(self, path):
        tool("magick", "-size", f"{self.w}x{self.h}", "-depth", "8", "rgb:-", path, input=self.data)

    def runs(self, color, y, x0=0, x1=None):
        """Horizontal [start, end) runs of exactly `color` in row y."""
        x1 = self.w if x1 is None else x1
        row = self.data[(y * self.w + x0) * 3:(y * self.w + x1) * 3]
        rgb = bytes(color)
        if rgb not in row:
            return []
        found = []
        for match in re.finditer(b"(?:" + re.escape(rgb) + b")+", row):
            start, end = -(-match.start() // 3), match.end() // 3  # snap to whole pixels
            if end > start:
                found.append((x0 + start, x0 + end))
        return found

    def boxes(self, color, region=None, min_w=1, min_h=1):
        """Bounding boxes (x, y, w, h) of 4-connected regions of `color`, in reading order."""
        x0, y0, x1, y1 = clip(region or (0, 0, self.w, self.h), self)
        parent, bounds, previous = {}, {}, []

        def find(node):
            while parent[node] != node:
                parent[node] = parent[parent[node]]
                node = parent[node]
            return node

        for y in range(y0, y1):
            current = []
            for start, end in self.runs(color, y, x0, x1):
                node = (y, start)
                parent[node], bounds[node] = node, (start, y, end, y + 1)
                for other_start, other_end, other in previous:
                    if other_start < end and start < other_end:
                        parent[find(node)] = find(other)
                current.append((start, end, node))
            previous = current
        merged = {}
        for node, (bx0, by0, bx1, by1) in bounds.items():
            box = merged.setdefault(find(node), [bx0, by0, bx1, by1])
            box[:] = min(box[0], bx0), min(box[1], by0), max(box[2], bx1), max(box[3], by1)
        found = [(a, b, c - a, d - b) for a, b, c, d in merged.values()
                 if c - a >= min_w and d - b >= min_h]
        return sorted(found, key=lambda box: (box[1] // 8, box[0]))

    def stems(self, color, region):
        """Glyph stems (≥ 6 px tall, narrow) of text drawn in `color`; anti-aliased edges of
        other text only hit an exact colour in isolated pixels."""
        return [box for box in self.boxes(color, region, 1, 6) if box[2] < 40]


def clip(region, img):
    x0, y0, x1, y1 = region
    return max(0, x0), max(0, y0), min(img.w, x1), min(img.h, y1)


def center(box):
    x, y, w, h = box
    return x + w // 2, y + h // 2


def area(box):
    return (box[0], box[1], box[0] + box[2], box[1] + box[3])


def within(box, region):
    x, y, w, h = box
    x0, y0, x1, y1 = region
    return x >= x0 and y >= y0 and x + w <= x1 and y + h <= y1


def file_color(path):
    """The top-left pixel of a fixture image."""
    return tuple(tool("magick", path, "-crop", "1x1+0+0", "-depth", "8", "rgb:-"))


# Processes ----------------------------------------------------------------------------------
class Display:
    """A private Xvfb display with a window manager, owned and torn down by this process."""

    def __init__(self, work):
        self.work, self.processes, self.report = work, [], None

    def start(self):
        work = self.work
        read, write = os.pipe()
        self.spawn(["Xvfb", "-displayfd", str(write), "-screen", "0", "1600x1600x24",
                    "-nolisten", "tcp"], work / "xvfb", pass_fds=(write,))
        os.close(write)
        # Keep the read end open while Xvfb lives: it may write the number in pieces.
        self.report, number = read, b""
        while not number.endswith(b"\n"):
            ready, _, _ = select.select([read], [], [], WAIT)
            check(ready, "Xvfb did not report a display")
            chunk = os.read(read, 64)
            check(chunk, "Xvfb exited before reporting a display")
            number += chunk
        number = number.decode().strip()
        check(number.isdigit(), f"Xvfb reported {number!r}")
        self.name = f":{number}"
        wait_until(lambda: self.ok("xdpyinfo"), "X server")
        self.spawn(["openbox", "--sm-disable"], work / "openbox", env=self.env())
        wait_until(lambda: self.ok("wmctrl", "-m"), "window manager", 60)
        self.map_typed_characters()
        self.wait_for_mapping()

    def wait_for_mapping(self):
        """Wait until openbox maps a probe window. `wmctrl -m` answers once openbox claims the
        screen, which on a slow machine comes before it handles map requests: the first app's
        window then stays unmapped for good. A probe whose request was dropped is replaced."""
        x11 = ctypes.CDLL("libX11.so.6")
        x11.XOpenDisplay.restype = ctypes.c_void_p
        x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
        x11.XDefaultRootWindow.restype = ctypes.c_ulong
        x11.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
        x11.XCreateSimpleWindow.restype = ctypes.c_ulong
        x11.XCreateSimpleWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong] + [ctypes.c_int] * 2 \
            + [ctypes.c_uint] * 3 + [ctypes.c_ulong] * 2
        for name in ("XMapWindow", "XDestroyWindow"):
            getattr(x11, name).argtypes = [ctypes.c_void_p, ctypes.c_ulong]
        x11.XFlush.argtypes = x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
        display = x11.XOpenDisplay(self.name.encode())
        check(display, "cannot open the display for the mapping probe")
        try:
            def mapped():
                window = x11.XCreateSimpleWindow(display, x11.XDefaultRootWindow(display),
                                                 0, 0, 10, 10, 0, 0, 0)
                x11.XMapWindow(display, window)
                x11.XFlush(display)
                try:
                    return wait_until(lambda: b"IsViewable" in tool(
                        "xwininfo", "-id", hex(window), env=self.env()), "a mapped probe", 5)
                except Failure:
                    return False
                finally:
                    x11.XDestroyWindow(display, window)
                    x11.XFlush(display)
            wait_until(mapped, "the window manager to map windows", 60)
        finally:
            x11.XCloseDisplay(display)

    def map_typed_characters(self):
        """Bind every non-ASCII character this replay types to its own keycode. Otherwise
        xdotool remaps a scratch key per character and reverts it before the app refetches the
        keymap, so the app drops the character."""
        # ponytail: overwrites the top keycodes (unused media keys on Xvfb); widen if a story
        # ever types more distinct characters than the 50 spared here.
        typed = sorted({c for c in Path(__file__).read_text(encoding="utf-8") if ord(c) > 127})
        x11 = ctypes.CDLL("libX11.so.6")
        x11.XOpenDisplay.restype = ctypes.c_void_p
        x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
        handle = x11.XOpenDisplay(self.name.encode())
        check(handle and len(typed) <= 50, f"cannot map {len(typed)} typed characters")
        display = ctypes.c_void_p(handle)
        low, high = ctypes.c_int(), ctypes.c_int()
        x11.XDisplayKeycodes(display, ctypes.byref(low), ctypes.byref(high))
        for offset, char in enumerate(typed):
            code = ord(char) if ord(char) < 0x100 else 0x1000000 + ord(char)
            symbols = (ctypes.c_ulong * 2)(code, code)
            x11.XChangeKeyboardMapping(display, high.value - offset, 2, symbols, 1)
        x11.XCloseDisplay(display)

    def env(self, **extra):
        keep = ("PATH", "LD_LIBRARY_PATH", "LANG", "LOCALE_ARCHIVE", "FONTCONFIG_FILE",
                "FONTCONFIG_PATH", "XDG_DATA_DIRS", "TZDIR")
        env = {key: os.environ[key] for key in keep if key in os.environ}
        home = self.work / "home"
        (home / "runtime").mkdir(parents=True, exist_ok=True)
        os.chmod(home / "runtime", 0o700)
        env.update(DISPLAY=self.name, HOME=str(home), XDG_RUNTIME_DIR=str(home / "runtime"),
                   XDG_SESSION_TYPE="x11", LANG=env.get("LANG", "C.UTF-8"))
        env.update(extra)
        return env

    def ok(self, *command):
        return subprocess.run(list(command), env=self.env(), stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL, timeout=15).returncode == 0

    def spawn(self, command, log, **kwargs):
        """Start `command` in its own process group, logging to `log`.log and pids.log. It is
        SIGKILLed if this replay dies first, so even a killed replay leaves no display or app."""
        with open(f"{log}.log", "ab") as out:
            process = subprocess.Popen([str(part) for part in command], stdout=out, stderr=out,
                                       start_new_session=True, preexec_fn=die_with_parent, **kwargs)
        self.processes.append(process)
        with open(self.work / "pids.log", "a") as pids:
            pids.write(f"{process.pid} {' '.join(map(str, command))}\n")
        return process

    def close(self):
        for process in reversed(self.processes):
            stop(process)
        if self.report is not None:
            os.close(self.report)


LIBC = ctypes.CDLL(None, use_errno=True)


def die_with_parent():
    LIBC.prctl(1, signal.SIGKILL)  # PR_SET_PDEATHSIG


def stop(process, grace=3.0):
    """SIGTERM, then SIGKILL, the process group; reap. Bounded."""
    for sig in (signal.SIGTERM, signal.SIGKILL):
        if process.poll() is not None:
            break
        try:
            os.killpg(process.pid, sig)
            process.wait(timeout=grace)
        except (ProcessLookupError, subprocess.TimeoutExpired):
            continue
    try:
        process.wait(timeout=grace)
    except subprocess.TimeoutExpired:
        pass


def leaked(root):
    """Live processes whose command line or working directory is under `root`."""
    found = []
    for entry in Path("/proc").iterdir():
        if not entry.name.isdigit() or int(entry.name) == os.getpid():
            continue
        try:
            cmdline = (entry / "cmdline").read_bytes().replace(b"\0", b" ").decode(errors="replace")
            cwd = os.readlink(entry / "cwd")
        except OSError:
            continue
        if str(root) in cmdline or cwd.startswith(str(root)):
            found.append((int(entry.name), cmdline.strip()))
    return found


class App:
    """One ui_acceptance process and its native window."""

    def __init__(self, display, binary, fixture, scenario, settings=None):
        self.display, self.fixture, self.scenario = display, Path(fixture), scenario
        self.fixture.mkdir(parents=True, exist_ok=True)
        settings_path = self.fixture / "native-fixture.json"
        if settings is not None and not settings_path.exists():
            settings_path.write_text(json.dumps(settings))
        # The calendar's URL opener resolves `xdg-open` on the app's own PATH only.
        fakebin = self.fixture.parent / f"{self.fixture.name}-bin"
        fakebin.mkdir(exist_ok=True)
        opener = fakebin / "xdg-open"
        opener.write_text(f'#!/bin/sh\nprintf "%s\\n" "$1" >> "{self.fixture}/opened-urls.log"\n')
        opener.chmod(0o755)
        self.process = display.spawn(
            [binary, "--fixture-dir", self.fixture, "--scenario", scenario],
            self.fixture.parent / f"{self.fixture.name}-app",
            env=display.env(PATH=f"{fakebin}:{os.environ['PATH']}"), cwd=self.fixture)
        self.wid = None

    def ready(self, size=None):
        try:
            self.wid = wait_until(self.find_window, f"{self.scenario} window", 90)
        except Failure:
            self.report_no_window()
            raise
        self.x("windowactivate", "--sync", self.wid)
        if size:
            self.resize(*size)
        self.park()
        wait_until(lambda: len(tabs(self.shot())) == len(TABS), "loaded header tabs", 90)

    def x(self, *args, timeout=15):
        return tool("xdotool", *args, env=self.display.env(), timeout=timeout).decode()

    def find_window(self):
        check(self.process.poll() is None, f"app exited early with {self.process.returncode}")
        found = subprocess.run(["xdotool", "search", "--onlyvisible", "--pid", str(self.process.pid)],
                               env=self.display.env(), stdout=subprocess.PIPE,
                               stderr=subprocess.DEVNULL, timeout=15).stdout.split()
        return found[0].decode() if found else None

    def report_no_window(self):
        """Record what X and the process show when no window turned visible: whether the app
        created an unmapped window, what the window manager manages, and where its threads wait."""
        env, pid = self.display.env(), self.process.pid
        sections = [("own windows", ["xdotool", "search", "--pid", str(pid)]),
                    ("managed windows", ["wmctrl", "-l", "-p"]),
                    ("window tree", ["xwininfo", "-root", "-tree"])]
        with open(self.fixture.parent / f"{self.fixture.name}-no-window.txt", "w") as out:
            for title, command in sections:
                result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=15)
                out.write(f"== {title}\n{result.stdout}{result.stderr}\n")
                if title == "own windows":
                    for wid in result.stdout.split():
                        info = subprocess.run(["xwininfo", "-id", wid], env=env,
                                              capture_output=True, text=True, timeout=15)
                        out.write(info.stdout + info.stderr)
            out.write("== threads (name state wchan)\n")
            for task in sorted(Path(f"/proc/{pid}/task").glob("*")):
                try:
                    status = dict(line.split(":\t", 1) for line in
                                  (task / "status").read_text().splitlines() if ":\t" in line)
                    wchan = (task / "wchan").read_text()
                except OSError:
                    continue
                out.write(f"{task.name} {status.get('Name')} {status.get('State')} {wchan}\n")

    def geometry(self):
        values = dict(line.split("=", 1) for line in self.x("getwindowgeometry", "--shell", self.wid).split())
        return int(values["WIDTH"]), int(values["HEIGHT"])

    def resize(self, width, height):
        self.x("windowsize", self.wid, width, height)
        wait_until(lambda: self.geometry() == (width, height), f"window size {width}x{height}")

    def shot(self):
        data = tool("import", "-silent", "-window", self.wid, "-depth", "8", "ppm:-",
                    env=self.display.env(MAGICK_THREAD_LIMIT="1"), timeout=30)
        header = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", data)
        check(header, "window capture is not a binary PPM")
        width, height, pixels = int(header[1]), int(header[2]), data[header.end():]
        check(len(pixels) == width * height * 3, "window capture size mismatch")
        self.last = Image(width, height, pixels)
        return self.last

    def park(self):
        """Move the pointer onto the header so no control renders hovered. Only park once the
        previous input's effect is observed: Iced applies a batch of input events at the latest
        pointer position, so moving away early can cancel a pending click."""
        self.x("mousemove", "--window", self.wid, 2, 2)

    def look(self, predicate, what, timeout=WAIT):
        """Wait for a capture where predicate(img) is truthy; return that value. Captures keep
        the pointer where the last input left it, so probes accept hovered colours."""
        return wait_until(lambda: predicate(self.shot()), what, timeout)

    def click(self, point):
        self.x("mousemove", "--window", self.wid, point[0], point[1], "click", 1)

    def type(self, text):
        self.x("type", "--delay", 30, "--", text, timeout=120)

    def key(self, *keys):
        self.x("key", "--delay", 60, *keys)

    def close_window(self):
        """A window-manager close request, as the title-bar close button sends."""
        tool("wmctrl", "-i", "-c", self.wid, env=self.display.env())

    def wait_exit(self, timeout=WAIT):
        try:
            return self.process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            raise Failure(f"app did not exit within {timeout:.0f}s") from None

    def alive(self):
        return self.process.poll() is None

    # Persisted and fake-service state ------------------------------------------------------
    @property
    def json_path(self):
        return self.fixture / "publications.json"

    def rows(self):
        return json.loads(self.json_path.read_text())

    def row(self, uuid):
        return next(row for row in self.rows() if row["uuid"] == uuid)

    def digest(self):
        return hashlib.sha256(self.json_path.read_bytes()).hexdigest()

    def lines(self, name):
        path = self.fixture / name
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def edit_rows(self, change):
        """An external, lock-respecting atomic edit of publications.json (another tool)."""
        with open(self.fixture / ".publications.json.lock", "a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            rows = self.rows()
            change(rows)
            temp = self.json_path.with_suffix(".external")
            temp.write_text(json.dumps(rows, indent=2, ensure_ascii=False))
            os.replace(temp, self.json_path)


def schedule_of(row):
    return row.get("apparitionTimestampIfDifferentThanSubmission", row["submissionTimestamp"])


# Views --------------------------------------------------------------------------------------
TABS = ("Pick", "Calendar")


def tabs(img):
    """Header tab buttons in order (the header wraps when narrow), each with whether it is
    the active one."""
    bar = (0, 0, img.w, content(img)[1])
    found = [(box, False) for color in (CONTROL, HOVER) for box in img.boxes(color, bar, 20, 15)]
    found += [(box, True) for box in img.boxes(CONTROL_PRESSED, bar, 20, 15)]
    return sorted(found, key=lambda item: (item[0][1] // 20, item[0][0]))


def navigate(app, name):
    index = TABS.index(name)
    header = app.look(lambda img: (found := tabs(img)) and len(found) == len(TABS) and found, "header tabs")
    if not header[index][1]:
        app.click(center(header[index][0]))
    app.look(lambda img: (found := tabs(img)) and len(found) == len(TABS) and found[index][1],
             f"{name} tab to become active")


def content(img):
    """The area between the header and footer bars."""
    top = next(y for y in range(img.h) if img.px(2, y) != HEADER)
    bottom = next(y for y in range(img.h - 1, 0, -1) if img.px(2, y) != HEADER) + 1
    return (0, top, img.w, bottom)


def footer(img):
    """Footer buttons: Refresh, Retry save, Keep editing, Discard drafts and close."""
    found = buttons(img, (0, content(img)[3], img.w, img.h))
    if len(found) == 3:  # Refresh is disabled during an active run.
        found.insert(0, (8, found[0][1], found[0][0] - 16, found[0][3]))
    check(len(found) == 4, f"footer shows {len(found)} buttons")
    return found


def press_footer(app, index):
    app.click(center(app.look(lambda img: footer(img), "footer")[index]))


def list_view(img):
    """The scrolled list's region (from its vertical scrollbar) and the scrollbar thumb; when
    everything fits, no thumb and the content area."""
    strip = (img.w - 60, 60, img.w, content(img)[3])
    thumb = img.boxes(THUMB, strip, 6, 10) + [b for b in img.boxes(HOVER, strip, 6, 10) if b[2] <= 12]
    parts = img.boxes(RAIL, strip, 6, 20) + thumb
    if not parts:
        return content(img), None
    top = min(y for _, y, _, _ in parts)
    bottom = max(y + h for _, y, _, h in parts)
    right = max(x + w for x, _, w, _ in parts)
    return (0, top, right, bottom), (thumb[0] if thumb else None)


def jump(app, fraction):
    """Click the scrollbar rail so the list jumps there, as dragging the scrollbar does."""
    try:
        (_, top, right, bottom), thumb = app.look(lambda img: (v := list_view(img))[1] and v,
                                                  "list scrollbar", 5)
    except Failure:
        return  # everything fits: nothing to scroll
    y = max(top + 8, min(bottom - 8, int(top + fraction * (bottom - top))))
    if thumb[1] - 3 <= y <= thumb[1] + thumb[3] + 3:
        return
    app.click((right - 5, y))
    # Loading previews grow their cards, so the thumb drifts after the jump: wait for the
    # jump itself, not for the thumb to stay put.
    app.look(lambda img: list_view(img)[1] != thumb, f"list to jump to {fraction:.0%}")


def scroll_by(app, delta):
    """Scroll the list by about `delta` px. A rail click centres the thumb on it and a thumb
    pixel scrolls viewport/thumb pixels; a target under the thumb is reached from the far end."""
    (_, top, _, bottom), thumb = list_view(app.shot())
    check(thumb, "nothing to scroll")
    y = thumb[1] + thumb[3] / 2 + delta * thumb[3] / (bottom - top)
    check(top <= y <= bottom, f"cannot scroll {delta} px")
    if abs(delta) < 8:
        return
    if thumb[1] - 3 <= y <= thumb[1] + thumb[3] + 3:
        jump(app, 0.0 if y > (top + bottom) / 2 else 1.0)
    jump(app, (y - top) / (bottom - top))


def buttons(img, region, min_w=30):
    """Buttons and pick lists, hovered or not, in reading order."""
    found = [box for color in (CONTROL, HOVER, CONTROL_PRESSED) for box in img.boxes(color, region, min_w, 18)]
    return sorted(found, key=lambda box: (box[1] // 8, box[0]))


def cards(img, region):
    """Card boxes in `region`, searched once per capture: previews() and gutters() share them."""
    if region not in img.cards:
        img.cards[region] = img.boxes(CARD, region, 150, 100)
    return img.cards[region]


def clear(img, box, color):
    """Every pixel of box is `color`: no text runs across this gap."""
    return crop(img, box) == bytes(color) * (box[2] * box[3])


def gutters(img, region):
    """The gaps right of cards with a neighbour in their row, inset from anti-aliased edges. A
    gap a card would fit in holds one `cards()` does not list, such as one still loading in a
    row scrolled partly out, which shows only its bottom edge: it is two gutters and a card,
    not a gutter."""
    listed = cards(img, region)
    return [(a[0] + a[2] + 2, a[1], b[0] - a[0] - a[2] - 4, a[3])
            for a, b in zip(listed, listed[1:])
            if abs(a[1] - b[1]) <= 2 and b[0] - a[0] - a[2] < min(a[2], b[2])]


def notice(img, region=None):
    """The amber confirmation banner and its buttons."""
    banners = img.boxes(NOTICE, region or content(img), 200, 30)
    if not banners:
        return None
    banner = banners[0]
    return banner, buttons(img, area(banner), 40)


class Palette:
    """Fixture artwork colours: colour <-> basename."""

    def __init__(self, entries):
        self.name = {tuple(rgb): name for name, rgb in entries}

    @classmethod
    def manifest(cls, path):
        return cls((entry["basename"], entry["rgb"]) for entry in json.loads(Path(path).read_text()))

    @classmethod
    def files(cls, paths):
        return cls((path.name, file_color(path)) for path in paths)

    def blocks(self, img, region):
        """Visible fixture images as (basename, box), in reading order."""
        x0, y0, x1, y1 = clip(region, img)
        colors = {img.px(x, y) for y in range(y0, y1, 5) for x in range(x0, x1, 5)}
        found = []
        for color in colors & self.name.keys():
            boxes = img.boxes(color, region, 6, 6)
            if boxes:
                found.append((self.name[color], max(boxes, key=lambda b: b[2] * b[3])))
        return sorted(found, key=lambda item: (item[1][1] // 12, item[1][0]))


def previews(app, palette, what, timeout=90, order=None):
    """Wait until artwork is listed and every card whose top is visible shows a fixture image
    (not "Loading preview…"); return (capture, list region, visible images). Other muted text,
    such as an unknown-prompt label or a placeholder, is legitimate. Given the list's `order`,
    also wait for the images to be one contiguous run of it: a card still loading is only a
    text line tall, so scrolled partly out it can hide wholly above the list's top edge."""

    def loaded(img):
        region, thumb = list_view(img)
        listed = cards(img, region)
        blocks = palette.blocks(img, region)
        # A card scrolled partly out starts on the region's top edge, and so does the first row
        # of a list scrolled to its top; only the thumb tells them apart.
        top = region[1] - 1 if thumb and thumb[1] <= region[1] + 1 else region[1] + 3
        for card in listed:
            if card[1] > top and card[1] + 40 < region[3]:  # top not clipped
                if not any(within(box, area(card)) for _, box in blocks):
                    return None
        return img, region, blocks

    def ready(img):
        found = loaded(img)
        return found if found and (order is None or contiguous(found[2], order)) else None

    return app.look(ready, f"every visible {what} card to show its own preview", timeout)


def contiguous(blocks, expected):
    """The listed images among `blocks` are one gap-free run of `expected`."""
    positions = [expected.index(name) for name, _ in blocks if name in expected]
    return not positions or positions == list(range(positions[0], positions[0] + len(positions)))


def assert_order(blocks, expected, what):
    """Visible images, in reading order, are one contiguous run of the list's own order."""
    check(blocks, f"no {what} artwork visible")
    names = [name for name, _ in blocks]
    check(len(set(names)) == len(names), f"{what} shows an image twice: {names}")
    check(all(name in expected for name in names), f"{what} shows foreign artwork {names}")
    positions = [expected.index(name) for name in names]
    run = list(range(positions[0], positions[0] + len(positions)))
    check(positions == run, f"{what} cards show artwork out of order: {positions}")
    return positions


def card_of(img, region, name, palette):
    """The card (box) that shows fixture image `name`."""
    for card in cards(img, region):
        if any(n == name and within(box, area(card)) for n, box in palette.blocks(img, area(card))):
            return card
    return None


def wide_buttons(img, card):
    return [box for box in buttons(img, area(card)) if box[2] > card[2] * 0.8]


def inputs(img, region):
    return img.boxes(WHITE, region, 40, 20)


def checkboxes(img, region):
    """Checked (grey) and unchecked (dark) boxes, in reading order, with their state."""
    found = [(box, True) for color in (CONTROL, HOVER) for box in img.boxes(color, region, 10, 10)
             if box[2] <= 20 and box[3] <= 20]
    found += [(box, False) for box in img.boxes(RAIL, region, 10, 10) if box[2] <= 20 and box[3] <= 20]
    # Not hovered, an unchecked box is only its 1 px outline, which anti-aliases to a dark grey
    # that depends on the box's sub-pixel position: pair left and right edges of any such grey.
    edges = [box for grey in outline_greys(img, region)
             for box in img.boxes(grey, region, 1, 10) if box[2] <= 2 and box[3] <= 20]
    pairs = [(x, y, x2 + w2 - x, h) for x, y, _, h in edges
             for x2, y2, w2, _ in edges if 12 <= x2 - x <= 18 and abs(y2 - y) <= 1]
    found += [(box, False) for box in pairs if hollow(img, box)]
    unique = []
    for box, state in sorted(found, key=lambda item: (item[0][1] // 8, item[0][0])):
        cx, cy = center(box)
        if all(abs(cx - center(b)[0]) > 4 or abs(cy - center(b)[1]) > 4 for b, _ in unique):
            unique.append((box, state))
    return unique


def hollow(img, box):
    """An outline's inside is one flat fill, unlike the space between two glyph strokes."""
    x, y, w, h = box
    cx, cy = center(box)
    fill = img.px(cx, cy)
    return all(img.px(i, cy) == fill for i in range(x + 3, x + w - 3)) and \
        all(img.px(cx, j) == fill for j in range(y + 1, y + h - 1))


def outline_greys(img, region):
    """Greys between the page and a checkbox outline's full colour present in `region`."""
    x0, y0, x1, y1 = clip(region, img)
    found = set()
    for y in range(y0, y1):
        row = img.data[(y * img.w + x0) * 3:(y * img.w + x1) * 3]
        found.update(row[i:i + 3] for i in range(0, len(row), 3))
    return [tuple(c) for c in found if c[0] == c[1] == c[2] and 0x22 <= c[0] <= 0x48]


def choose(app, pick_list, index, count):
    """Open a pick list and click its `index`th of `count` options. The open menu is a #323232
    panel under the list with the current option highlighted."""
    x, y, w, h = pick_list
    app.click(center(pick_list))
    below = (x, y + h, x + w, y + h + 40 * count)

    def menu(img):
        parts = [b for color in (RAIL, HOVER) for b in img.boxes(color, below, w - 10, 10)]
        if not parts:
            return None
        top, bottom = min(b[1] for b in parts), max(b[1] + b[3] for b in parts)
        return (top, bottom) if bottom - top > 20 * count else None

    top, bottom = app.look(menu, "pick list menu")
    app.click((x + 12, int(top + (bottom - top) * (index + 0.5) / count)))
    app.look(lambda img: not menu(img), "pick list menu to close")


def type_into(app, box, text, lines=None):
    """Focus an input, select all, then type (lines joined by Return in an editor)."""
    app.click((box[0] + 8, box[1] + box[3] // 2))
    app.look(lambda img: field_focused(img, box), "focus on the field before typing")
    app.key("ctrl+a")
    for index, line in enumerate(lines or [text]):
        if index:
            app.key("Return")
        app.type(line)


# Stories ------------------------------------------------------------------------------------
STORIES = []


def story(function):
    STORIES.append(function)
    return function


class Context:
    """One story's directory, apps and failure evidence."""

    def __init__(self, display, binary, root):
        self.display, self.binary, self.root = display, binary, root
        self.root.mkdir(parents=True)
        self.apps = []

    def launch(self, scenario, fixture="fixture", settings=None, size=None):
        app = App(self.display, self.binary, self.root / fixture, scenario, settings)
        self.apps.append(app)
        app.ready(size)
        return app

    def evidence(self):
        for index, app in enumerate(self.apps):
            if app.alive() and app.wid:
                try:
                    if getattr(app, "last", None):
                        app.last.save(self.root / f"failure-{index}-last-probed.png")
                    app.shot().save(self.root / f"failure-{index}.png")
                except Exception as error:  # evidence is best effort; the failure is reported
                    print(f"  capture failed: {error}")

    def close(self):
        for app in self.apps:
            stop(app.process)
        remaining = leaked(self.root)
        for pid, _ in remaining:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        check(not remaining, f"processes outlived the story: {remaining}")


def close_and_wait(app, timeout=WAIT):
    app.close_window()
    code = app.wait_exit(timeout)
    check(code == 0, f"app exited with {code}")


def basenames(app, keep=lambda row: True):
    return [row["files"][0]["basename"] for row in app.rows() if keep(row)]


@story
def launch_and_close_every_scenario(ctx):
    """Each fixture scenario opens, renders its data without writing, and exits on a window
    close within the bound, leaving no process behind."""
    for scenario in ("empty", "history", "mixed", "publish", "calendar", "calendar-drag-dated",
                     "prompt-search", "prompt-search-missing-archive", "gallery"):
        app = ctx.launch(scenario, fixture=scenario)
        before = app.digest()
        navigate(app, "Calendar")
        # A week of day cells: the empty ones and today's outlined one, which the calendar
        # fixture's cards for today fill once the board has scrolled to today's week.
        app.look(lambda img: len(img.boxes(DAY, board(img), 40, 40)
                                 + img.boxes(TODAY, board(img), 40, 40)) >= 7, "Calendar month grid")
        check(app.digest() == before, f"{scenario}: rendering changed publications.json")
        close_and_wait(app)


def pick_controls(img):
    """The Pick controls (limit list, then Search): the first grid cell, left of and above
    every candidate card."""
    region = content(img)
    below = [card[1] for card in cards(img, region) if card[0] < 100]
    first_card_x = min([card[0] for card in cards(img, region) if card[0] > 100] or [img.w])
    area_ = (0, region[1], first_card_x, min(below or [region[3]]))
    found = buttons(img, area_, 40)
    return found if len(found) >= 2 else None


def search(app, limit_index=None):
    """Press Search (optionally choosing a candidate limit first) at the top of Pick, and wait
    for its result line: until then the screen still shows the previous list."""
    navigate(app, "Pick")
    jump(app, 0.0)
    if limit_index is not None:
        choose(app, app.look(pick_controls, "Pick controls")[0], limit_index, 5)
    status = header_status(app.shot())
    app.click(center(app.look(pick_controls, "Pick controls")[-1]))
    app.look(lambda img: header_status(img) != status, "the search's result line")


def list_names(app, palette, what):
    """Page down the list; return every artwork seen, asserting at each stop that every visible
    card shows its own preview. A rail click just past the thumb centres the thumb there: half a
    viewport per stop. Cards growing as they load drift the view further, which can skip a row,
    so a stop sharing no card with the previous one backs up: each view is a contiguous run of
    the list, so overlapping views leave no gap. (xdotool wheel clicks do not reach Iced on Xvfb.)"""
    jump(app, 0.0)
    seen, previous, backups = [], [], 0
    while True:
        names = [name for name, _ in previews(app, palette, what)[2]]
        app.park()  # a hovered list restyles its scrollbar
        (_, top, right, bottom), thumb = list_view(app.shot())
        if previous and not set(names) & set(previous):
            backups += 1
            check(backups <= 10 and thumb, f"{what} keeps skipping rows")
            jump(app, (thumb[1] - 5 - top) / (bottom - top))
            continue
        seen += [name for name in names if name not in seen]
        previous = names
        if thumb is None or thumb[1] + thumb[3] + 5 > bottom - 5:  # rail padding: the end
            return seen
        jump(app, (thumb[1] + thumb[3] + 5 - top) / (bottom - top))


def search_paths(app):
    """The Pick search-path checkboxes (scrolled into view) with their states."""
    jump(app, 0.0)
    return app.look(lambda img: checkboxes(img, (0, 0, 400, img.h)), "search path checkboxes")


@story
def pick_search_limit_subset_selection_and_delete(ctx):
    app = ctx.launch("gallery", size=(1580, 1550))  # five columns, tall: fewer stops
    palette = Palette.manifest(app.fixture / "gallery-fixture-manifest.json")
    art = sorted(path.name for path in (app.fixture / "art").glob("gallery-*.png"))
    more = sorted(path.name for path in (app.fixture / "more").glob("*.png"))
    every = set(art + more)
    search(app)  # startup limit 25, every configured root selected
    first = list_names(app, palette, "Pick")
    check(len(first) == 25 and set(first) <= every, f"limit 25 listed {len(first)}")
    search(app, limit_index=2)  # 50
    second = list_names(app, palette, "Pick")
    check(set(second) == every, f"limit 50 listed {len(second)} of {len(every)}; missing {sorted(every - set(second))}")
    search(app, limit_index=0)  # 0: an empty search
    app.look(lambda img: not cards(img, content(img)), "an empty candidate list")
    # Subset: untick the first configured root, keep `more`.
    boxes = search_paths(app)
    check(len(boxes) == 2 and all(state for _, state in boxes), f"search paths {boxes}")
    app.click(center(boxes[0][0]))
    app.look(lambda img: not checkboxes(img, (0, 0, 400, img.h))[0][1], "art unticked")
    search(app, limit_index=4)  # 100
    subset = list_names(app, palette, "Pick subset")
    check(sorted(subset) == more, f"subset listed {subset}")
    app.click(center(search_paths(app)[0][0]))
    app.look(lambda img: checkboxes(img, (0, 0, 400, img.h))[0][1], "art ticked")
    search(app)
    jump(app, 0.0)
    img, region, blocks = previews(app, palette, "Pick")
    # Selection: the card showing image A is the candidate A that becomes a publication.
    name, box = blocks[0]
    card = card_of(img, region, name, palette)
    pick_button, delete_button = wide_buttons(img, card)[:2]
    app.click(center(pick_button))
    wait_until(lambda: name in basenames(app), f"{name} to be picked")
    app.look(lambda img: tabs(img)[0][1], "Pick to stay open after a pick")
    jump(app, 0.0)
    img, region, blocks = previews(app, palette, "Pick")
    check(name not in [n for n, _ in blocks], f"picked {name} is still offered in Pick")
    # Delete: cancel keeps the file; confirm removes it and its card. Narrower, the banner's long
    # path must wrap rather than push its buttons out of the window or run under them.
    # From the list's end, the confirmation must still show: it stays above the scrolled list.
    app.resize(1100, 1000)
    jump(app, 1.0)
    img, region, blocks = previews(app, palette, "Pick")
    name = next(n for n, _ in reversed(blocks) if card_of(img, region, n, palette))
    target = app.fixture / ("art" if name in art else "more") / name
    before = app.digest()
    for confirm in (False, True):
        card = card_of(app.shot(), region, name, palette)
        app.click(center(wide_buttons(app.shot(), card)[1]))
        banner, found = app.look(notice, "delete confirmation")
        # Whole buttons: "Cancel", the narrower, is about 72 px wide.
        check(len(found) == 2 and min(b[2] for b in found) >= 60,
              f"the delete confirmation clips its buttons {found} at {banner}")
        if confirm:  # narrower than the path's digest segment: it wraps beside the buttons
            app.resize(560, 1000)
            banner, found = app.look(lambda img: (n := notice(img)) and len(n[1]) == 2 and n,
                                     "delete confirmation at 560 px")
            gap = (found[0][0] - 6, banner[1] + 2, 4, banner[3] - 4)
            check(clear(app.last, gap, NOTICE), f"the delete path runs under its buttons {found}")
        confirm_button, cancel_button = found
        app.click(center(confirm_button if confirm else cancel_button))
        app.look(lambda img: not notice(img), "the confirmation to close")
        check(target.exists() != confirm, f"{target} exists={target.exists()} after confirm={confirm}")
    app.look(lambda img: name not in [n for n, _ in palette.blocks(img, content(img))],
             f"deleted {name} to leave the list")
    check(app.digest() == before, "deleting an unpicked file changed publications.json")
    # Each tab keeps its own scroll: Pick resumes where it was left after visiting Calendar.
    jump(app, 0.5)
    previews(app, palette, "Pick")
    app.park()
    thumb = list_view(app.shot())[1]
    navigate(app, "Calendar")
    navigate(app, "Pick")
    app.park()
    app.look(lambda img: list_view(img)[1] == thumb, "Pick to resume its scroll")
    close_and_wait(app)


def crop(img, box):
    x, y, w, h = box
    return b"".join(img.data[((y + r) * img.w + x) * 3:((y + r) * img.w + x + w) * 3] for r in range(h))


class InodeWatch:
    """Counts atomic replacements of a file (a new inode each) while active."""

    def __init__(self, path):
        self.path, self.inodes, self.running = path, set(), True
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()
        # A save before the first poll would leave only its new inode: zero replacements.
        wait_until(lambda: self.inodes, f"a first look at {path.name}", 5)

    def look(self):
        try:
            self.inodes.add(os.stat(self.path).st_ino)
        except FileNotFoundError:
            pass

    def run(self):
        while self.running:
            self.look()
            time.sleep(0.01)

    def stop(self):
        self.running = False
        self.thread.join(timeout=5)
        self.look()  # a save after the thread's last poll still counts
        return len(self.inodes) - 1


def header_status(img):
    """Pixels of the header's status message, right of the tabs."""
    right = max(x + w for (x, _, w, _), _ in tabs(img))
    return crop(img, (right + 4, 0, img.w - right - 4, content(img)[1]))


def pressed(img, box):
    return img.px(box[0] + 4, box[1] + box[3] // 2) == CONTROL_PRESSED


def publish_button(img, enabled=True):
    colors = (PUBLISH_READY, PUBLISH_HOVER) if enabled else (PUBLISH_DISABLED,)
    region = content(img)
    return next((box for color in colors for box in img.boxes(color, region, 95, 20)), None)


# ponytail: match only (1) and (2) in the replay font; use OCR if stories need arbitrary labels.
# Each integer is one row of a glyph's bright-pixel mask, from top to bottom.
READY_DIGITS = {
    1: (28, 44, 12, 12, 12, 12, 12, 12, 12, 12, 12, 63),
    2: (60, 99, 1, 1, 3, 3, 6, 12, 24, 48, 96, 127),
}


def publish_count_is(img, count):
    """Read the final parenthesized digit, not the button width or a change in ink."""
    if not (box := publish_button(img)):
        return False
    x, y, w, h = box
    ink = [[img.px(col, row)[0] >= 160 for col in range(x, x + w)] for row in range(y, y + h)]
    columns = "".join("#" if any(col) else "." for col in zip(*ink))
    glyphs = []
    for match in list(re.finditer(r"#+", columns))[-3:]:
        start, end = match.span()
        rows = [sum(on << index for index, on in enumerate(reversed(row[start:end]))) for row in ink]
        glyphs.append(tuple(row for row in rows if row))
    suffix = ((1, 3, 2, 2, 6, 4, 4, 4, 4, 6, 2, 2, 3, 1), READY_DIGITS[count],
              (4, 4, 2, 2, 2, 3, 3, 3, 3, 2, 2, 2, 4, 4))
    # Allow a few antialiased edge pixels, including when the pointer hovers the button.
    return len(glyphs) == 3 and all(len(glyph) == len(expected)
                                  and sum((a ^ b).bit_count() for a, b in zip(glyph, expected)) <= 6
                                  for glyph, expected in zip(glyphs, suffix))


def publish_area(img):
    top = max((y + h for _, y, _, h in toolbar(img)), default=content(img)[1])
    area_ = board(img)
    return (area_[0], top, area_[2], area_[1])


def field_focused(img, box):
    x, _ = center(box)
    top = box[1]
    # The 1px accent border may be antialiased at a fractional y position.
    return any(b - r >= 35 for r, _, b in (img.px(x, dy) for dy in (top - 2, top - 1)))


def publishing_panel_checks(img, side):
    # Only the checkbox column, not grey letter strokes from its labels.
    x, y, _, h = side
    return checkboxes(img, (x + 9, y, x + 28, y + h))


def selected_platform(row, platform):
    return any(a["platformName"] == platform for a in row["apparitions"])


def published_card(app, palette, name):
    if panel(app.shot()):
        app.key("Escape")
        app.look(lambda img: not panel(img), "close previous panel")
    app.look(lambda img: name in thumbs(img, palette), f"{name} in Calendar")
    return select_card(app, palette, name)


@story
def publish_platform_selection_is_not_submission(ctx):
    app = ctx.launch("publish-selection", size=(1440, 1200))
    before = app.rows()
    palette = Palette.files(app.fixture.glob("art/*.png"))
    first = before[0]["uuid"]
    navigate(app, "Calendar")
    img, side, _ = published_card(app, palette, "20.png")
    # Native Tab reaches a publishing checkbox after the cards, without F6.
    for row in before:
        name = row["files"][0]["basename"]
        app.key("Tab")
        def outlined(img):
            thumb = thumbs(img, palette).get(name)
            return thumb and framed(focus_edge(img), thumb, 30)
        app.look(outlined, f"Tab focus on {name}")
    app.key("Tab")
    img = app.look(lambda img: img.boxes(ACCENT, publish_area(img), 90, 1) and img,
                   "visible keyboard focus on the DeviantArt toolbar checkbox")
    img.save(ctx.root / "publishing-keyboard-focus.png")
    app.key("space")
    wait_until(lambda: da(app.row(first)), "bulk selection from keyboard")
    wait_until(lambda: all(da(row) for row in app.rows()), "bulk selection includes offscreen cards")

    def panel_cell(img, index, checked, *, options):
        visible = preview_in_panel(img, palette, "20.png")
        if not visible or not publish_button(img):
            return None
        boxes = publishing_panel_checks(img, visible[1])
        # Lock, DeviantArt, four option checks if selected, then SubscribeStar.
        if len(boxes) == (7 if options else 3) and boxes[index][1] == checked:
            return boxes[index][0]

    def activate_cell(locate, reverse=False, *, focus_only=False):
        side = app.look(panel, "an open panel")
        # Start without a focused widget; its outline can cover an unchecked box's border.
        app.click((side[0] + 30, side[1] + 22))
        box = app.look(locate, "the intended panel checkbox in its saved state")
        if not reverse:
            # The time input precedes the first delivery checkbox in normal focus order.
            time_box = date_inputs(app.last, panel(app.last))[1]
            app.click(center(time_box))
            app.look(lambda img: field_focused(img, time_box), "focus on the preceding time input")
        app.key("shift+Tab" if reverse else "Tab")
        x, y = center(box)
        app.look(lambda img: img.boxes(ACCENT, (x - 12, y - 23, img.w - 24, y + 23), 60, 1),
                 "visible focus on the intended platform checkbox")
        if not focus_only:
            app.key("space")

    activate_cell(lambda img: panel_cell(img, 1, True, options=True))
    wait_until(lambda: not da(app.row(first)), "clear just this DeviantArt target by keyboard")
    activate_cell(lambda img: panel_cell(img, 1, False, options=False), focus_only=True)
    before_retick = app.last
    visible = thumbs(before_retick, palette).keys()
    check(len(visible) > 1 and preview_in_panel(before_retick, palette, "20.png"),
          "the board thumbnails and open panel preview must be visible before reticking")
    before_retick.save(ctx.root / "da-retick-before.png")
    app.x("key", "--delay", 0, "space")
    img = immediate = app.shot()
    # Check every capture before looking at the checkbox. Waiting for the images would hide a flash.
    deadline = time.monotonic() + WAIT
    while True:
        check(visible <= thumbs(img, palette).keys() and preview_in_panel(img, palette, "20.png"),
              "reticking DeviantArt hid a visible board thumbnail or the panel preview")
        if panel_cell(img, 1, True, options=True):
            break
        check(time.monotonic() < deadline, "the DeviantArt retick did not show in the open panel")
        img = app.shot()
    immediate.save(ctx.root / "da-retick-immediate.png")
    img.save(ctx.root / "da-retick-updated.png")
    check(da(app.row(first)), "retick just this DeviantArt target by keyboard")
    for checked in (True, False, True):
        activate_cell(lambda img: panel_cell(img, -1, checked, options=True), reverse=True)
        wait_until(lambda: selected_platform(app.row(first), "subscribestar") != checked,
                   f"toggle SubscribeStar from {checked} by keyboard")
    clear_ss = lambda img: panel_cell(img, -1, False, options=True)
    press_footer(app, 0)
    app.look(clear_ss, "SubscribeStar visibly clear after Refresh")
    check(not selected_platform(app.row(first), "subscribestar"), "Refresh restored a cleared selection")
    app.key("Escape")
    app.look(lambda img: not panel(img), "close panel")

    def bulk(index, checked):
        app.park()

        def header(img):
            boxes = checkboxes(img, publish_area(img))
            if len(boxes) == 2 and boxes[index][1] == checked:
                box = boxes[index][0]
                # With the pointer parked, an unchecked enabled box is hollow. A save
                # also draws unchecked boxes, but with a disabled fill until it lands.
                if checked or img.px(*center(box)) == PAGE:
                    return box
        app.click(center(app.look(header, "editable toolbar bulk control")))

    bulk(0, True)
    wait_until(lambda: all(not da(row) for row in app.rows()[:-1]), "clear editable DA cells")
    check(da(app.rows()[-1]) == da(before[-1]), "bulk action changed a sent delivery")
    bulk(1, False)
    wait_until(lambda: all(selected_platform(row, "subscribestar") for row in app.rows()),
               "SubscribeStar tick-all includes the still-editable sent card")
    app.look(lambda img: publish_button(img, enabled=False), "selection-only targets do not enable Publish")
    bulk(1, True)
    wait_until(lambda: not any(selected_platform(row, "subscribestar") for row in app.rows()), "clear SubscribeStar")
    published_card(app, palette, "23.png")
    sent = before[-1]["uuid"]
    for checked in (False, True):
        def after_delivery(img):
            visible = preview_in_panel(img, palette, "23.png")
            boxes = visible and publishing_panel_checks(img, visible[1])
            return boxes and boxes[-1][1] == checked and boxes[-1][0]

        activate_cell(after_delivery, reverse=True)
        wait_until(lambda: selected_platform(app.row(sent), "subscribestar") != checked,
                   f"toggle SubscribeStar from {checked} on a sent card")
        check(da(app.row(sent)) == da(before[-1]), "keyboard edited a sent delivery")
    check(not app.lines("worker-calls.jsonl"), "selection or Refresh reached the fake worker")
    close_and_wait(app)


@story
def calendar_retry_custom_date_after_resolving_options(ctx):
    app = ctx.launch("publish", settings={"deviantart_start_at_first_date": True}, size=(1440, 1350))
    row = app.rows()[0]
    uuid = row["uuid"]
    earlier = datetime.datetime.fromtimestamp(schedule_of(row), PARIS) - datetime.timedelta(days=1)
    wanted = earlier.replace(hour=12, minute=34)
    palette = Palette.files(app.fixture.glob("art/*.png"))
    navigate(app, "Calendar")
    img, side, _ = published_card(app, palette, "20.png")

    date, time_ = date_inputs(img, side)
    type_into(app, date, wanted.strftime("%Y-%m-%d"))
    type_into(app, time_, wanted.strftime("%H:%M"))
    type_into(app, inputs(app.last, area(side))[-1], "6.25")
    dirty = app.look(lambda img: len(panel_buttons(img, side)) == 7 and img,
                     "the typed date, time and dirty options")
    dirty.save(ctx.root / "date-typed.png")
    status, before = header_status(dirty), app.digest()
    app.click(center(panel_buttons(dirty, side)[2]))  # Save custom
    refused = app.look(lambda img: header_status(img) != status and img, "the refused date save")
    refused.save(ctx.root / "date-refused.png")
    check(app.digest() == before, "a refused date save wrote publications.json")

    app.click(center(panel_buttons(refused, panel(refused))[4]))  # Save options, after Unschedule
    saved(app, uuid, "price saved", lambda row: da(row).get("priceIfNotFree") == 6.25)
    clean = app.look(lambda img: (found := preview_in_panel(img, palette, "20.png"))
                     and len(panel_buttons(img, found[1])) == 5 and img, "the settled panel after saving options")
    app.click(center(panel_buttons(clean, panel(clean))[2]))  # retry Save custom without typing again
    # The exact timestamp proves both fields survived; the header changes the text's pixel origin.
    saved(app, uuid, "retained custom date saved", lambda row: schedule_of(row) == int(wanted.timestamp()))
    check(da(app.row(uuid)).get("priceIfNotFree") == 6.25, "the date retry changed the saved price")
    check(not app.lines("worker-calls.jsonl"), "retrying a date called the fake worker")
    close_and_wait(app)


@story
def calendar_refused_unschedule_preserves_custom_date(ctx):
    app = ctx.launch("calendar-board", size=(1440, 1500))
    name = BOARD[-1]  # Holds an unknown-outcome receipt seeded by the fixture.
    row = by_name(app)[name]
    uuid = row["uuid"]
    wanted = datetime.datetime.fromtimestamp(schedule_of(row), KIRITIMATI).replace(hour=13, minute=34)
    palette = Palette.files(app.fixture.glob("art/board-*.png"))
    navigate(app, "Calendar")
    img, side, _ = published_card(app, palette, name)
    date, time_ = date_inputs(img, side)
    tomorrow = wanted + datetime.timedelta(days=1)
    type_into(app, date, tomorrow.strftime("%Y-%m-%d"))
    type_into(app, time_, tomorrow.strftime("%H:%M"))
    before = app.digest()
    img = app.shot()
    status = header_status(img)
    app.click(center(panel_buttons(img, side)[3]))  # Unschedule
    refused = app.look(lambda img: header_status(img) != status and img, "the refused Unschedule")
    refused.save(ctx.root / "unschedule-refused.png")
    check(app.digest() == before, "refused Unschedule changed publications.json")

    def confirmation(img):
        side = panel(img)
        found = side and notice(img, area(side))
        return found and len(found[1]) == 2 and found[1][1]

    app.click(center(app.look(confirmation, "Confirm not submitted on the held card")))
    check(app.digest() == before, "confirming non-submission rewrote the plan")
    clean = app.look(lambda img: preview_in_panel(img, palette, name) and publish_button(img) and img,
                     "the reconciled card's settled panel")
    app.click(center(panel_buttons(clean, panel(clean))[2]))  # Save custom without typing again
    saved(app, uuid, "the original custom date and time saved", lambda row: schedule_of(row) == int(tomorrow.timestamp()))
    check(not app.lines("worker-calls.jsonl"), "reconciliation or date saves called the fake worker")
    close_and_wait(app)


@story
def publish_options_keyboard_drift_failure_retry_and_reconcile(ctx):
    settings = {"worker_outcomes": ["failed", "scheduled", "unknown", "scheduled"]}
    app = ctx.launch("publish", settings=settings, size=(1440, 1350))
    palette = Palette.files(app.fixture.glob("art/*.png"))
    first, second = (f"00000000-0000-4000-8000-{n:012}" for n in (20, 21))
    navigate(app, "Calendar")
    app.park()
    app.look(lambda img: publish_count_is(img, 2), "displayed Publish ready (2)")
    app.last.save(ctx.root / "publish-ready-2.png")
    published_card(app, palette, "20.png")
    app.resize(600, 650)
    choices = app.look(lambda img: below_board(img) and len(found := toolbar(img)) == 5 and found,
                       "all five AI controls with the panel below the narrow board")
    check(all(box[2] >= width for box, width in zip(choices, (95, 95, 130, 110, 150))),
          f"a narrow toolbar control is clipped: {choices}")
    for index in (1, 3, 0):  # Local, second model, then restore OpenRouter
        box = app.look(lambda img: len(found := toolbar(img)) == 5 and found[index], "AI choice")
        app.click(center(box))
        app.look(lambda img: pressed(img, box), "the narrow AI choice to activate")
    app.shot().save(ctx.root / "narrow-toolbar.png")
    app.resize(1440, 1350)
    app.look(lambda img: not below_board(img) and preview_in_panel(img, palette, "20.png"),
             "the restored wide sidebar")
    side = panel(app.last)
    price = app.look(lambda img: len(boxes := inputs(img, area(side))) == 5 and boxes[-1], "price field")
    before = app.digest()
    app.click(center(price))
    app.look(lambda img: field_focused(img, price), "focus on price")
    app.type("lu")
    check(app.digest() == before and panel(app.shot()), "typing in price moved a card or closed its panel")
    img = app.look(lambda img: len(panel_buttons(img, side)) >= 7 and img,
                   "dirty options show Save and Discard")
    status = header_status(img)
    app.click(center(panel_buttons(img, side)[0]))
    app.look(lambda img: header_status(img) != status and preview_in_panel(img, palette, "20.png"),
             "invalid price to refuse Close and retain the original panel")
    check(app.digest() == before, "refused Close wrote invalid options")
    app.last.save(ctx.root / "invalid-price-close.png")
    type_into(app, price, "0")
    boxes = publishing_panel_checks(app.last, side)
    app.click(center(boxes[3][0]))  # second fixture tier, after Lock and DA
    app.look(lambda img: len(boxes := publishing_panel_checks(img, side)) >= 4 and boxes[3][1], "tier draft ticked")
    app.click(center(panel_buttons(app.last, side)[-3]))  # Save, Discard, Delete
    wait_until(lambda: da(app.row(first)).get("tiers") == ["Fixture Premium"], "options saved")
    check(da(app.row(first)).get("priceIfNotFree") == 0, "zero price was not saved")
    def labelled_price(img):
        if (preview_in_panel(img, palette, "20.png") and len(fields := inputs(img, area(side))) == 5
                and len(panel_buttons(img, side)) < 7):
            x, y, w, _ = fields[-1]
            return img.stems(INK, (x, y - 22, x + w, y)) and img

    app.look(labelled_price, "persistent price label above the populated field").save(ctx.root / "price-label.png")
    type_into(app, inputs(app.last, area(side))[-1], "7.5")
    app.look(lambda img: len(panel_buttons(img, side)) >= 7, "the next price edit to be dirty")
    select_card(app, palette, "21.png")
    check(da(app.row(first)).get("priceIfNotFree") == 7.5, "switching cards did not save the price")
    # An editor may still own Escape after a checkbox captures its mouse press.
    close = app.look(lambda img: (side := panel(img)) and buttons(img, area(side), 40)[0],
                     "panel Close")
    app.click(center(close))
    app.look(lambda img: not panel(img), "close options panel")

    # The toolbar's saved count is not dispatch authority: disk drift must fail before worker start.
    app.look(lambda img: "20.png" in thumbs(img, palette) and publish_count_is(img, 2),
             "the options reload and displayed Publish ready (2)")
    app.edit_rows(lambda saved: deselect(saved, second))
    press_publish(app)
    app.look(lambda img: publish_count_is(img, 1), "displayed Publish ready (1) after drift reload")
    app.last.save(ctx.root / "publish-ready-1.png")
    check(not app.lines("worker-calls.jsonl"), "a drifted run reached the worker")
    press_publish(app)
    wait_until(lambda: len(app.lines("worker-calls.jsonl")) == 1 and not publishing(app), "safe failure")
    check(da(app.row(first))["state"] == "unpublished", "a safe failure must stay retryable")
    _, side, _ = published_card(app, palette, "21.png")
    box = app.look(lambda img: len(cells := publishing_panel_checks(img, side)) >= 2 and not cells[1][1] and cells[1][0], "second DA checkbox")
    app.click(center(box))
    wait_until(lambda: da(app.row(second)), "second row reselected")
    press_publish(app)
    wait_until(lambda: len(app.lines("worker-calls.jsonl")) == 3 and not publishing(app), "retry run")
    check(da(app.row(first))["state"] == "published_or_scheduled", "retried failure not recorded")
    check(da(app.row(second))["state"] == "unpublished", "unknown outcome must not look published")
    app.look(lambda img: publish_button(img, enabled=False), "unknown outcome blocks Publish")
    close_and_wait(app)
    app = ctx.launch("publish", size=(900, 1100))
    navigate(app, "Calendar")
    jump(app, 0.4)
    digest = app.digest()
    warn = app.look(lambda img: buttons(img, publish_area(img), 165), "toolbar unresolved attempt")[-1]
    app.click(center(warn))
    _, side, _ = app.look(lambda img: preview_in_panel(img, palette, "21.png"), "warning opens affected card")
    check(app.digest() == digest and len(app.lines("worker-calls.jsonl")) == 3,
          "opening an attempt wrote to the store or submitted")
    jump(app, 1.0)
    banner, (_, not_submitted) = app.look(lambda img: notice(img, area(side)), "both reconciliation actions")
    value = inputs(app.last, area(banner))[-1]
    app.click(center(value))
    app.type("https://example.test/lu")
    app.key("Escape")
    check(app.digest() == digest and panel(app.shot()), "typing a URL acted on the card")
    app.shot().save(ctx.root / "reconcile-panel.png")
    app.click(center(not_submitted))
    app.look(publish_button, "attempt reconciled; publishing available")
    check(len(app.lines("worker-calls.jsonl")) == 3, "reconciliation resubmitted")
    press_publish(app)
    wait_until(lambda: len(app.lines("worker-calls.jsonl")) == 4 and not publishing(app), "explicit post-reconcile run")
    check(da(app.row(second))["state"] == "published_or_scheduled", "reconciled retry not recorded")
    check([c["uuid"] for c in app.lines("worker-calls.jsonl")] == [first, first, second, second], "wrong targets sent")
    close_and_wait(app)


def da(row):
    return next((a for a in row.get("apparitions", []) if a["platformName"] == "deviantart"), None)


def deselect(rows, target):
    row = next(r for r in rows if r["uuid"] == target)
    row["apparitions"] = [a for a in row["apparitions"] if a["platformName"] != "deviantart"]


def publishing(app):
    img = app.shot()
    action = publish_button(img, enabled=False)
    return bool(action and any(abs(box[1] - action[1]) <= 1 and box[0] > action[0]
                               for box in buttons(img, publish_area(img))))


def press_publish(app):
    action = app.look(publish_button, "enabled Publish ready (N)")
    app.x("mousemove", "--window", app.wid, *center(action))
    app.look(lambda img: img.boxes(PUBLISH_HOVER, area(action), 95, 20),
             "the enabled Publish button under the pointer")
    app.x("click", 1)
    return action


def close_choices(app):
    """The Wait / Cancel buttons a close request offers above the footer while publishing."""
    return app.look(lambda img: buttons(img, (0, content(img)[3] - 60, img.w, content(img)[3]), 60),
                    "Wait / Cancel close choices")


@story
def gated_publish_survives_every_close_route(ctx):
    settings = {"worker_gate": True, "worker_outcomes": ["scheduled", "scheduled"]}
    app = ctx.launch("publish", settings=settings)
    navigate(app, "Calendar")
    press_publish(app)
    started = app.fixture / "worker-1-started"
    wait_until(started.exists, "the gated worker to start")
    worker = int((app.fixture / "worker-1-pgid").read_text())
    app.close_window()
    wait_buttons = close_choices(app)
    check(len(wait_buttons) == 2, f"close choices {wait_buttons}")
    press_footer(app, 3)  # Discard drafts and close
    stays(app.alive, "app while publishing", 2)
    img = app.shot()
    check(not publish_button(img) and len(buttons(img, (0, content(img)[3], img.w, img.h))) == 3,
          "Publish and Refresh must be disabled while held")
    app.click(center(publish_button(img, enabled=False)))
    check(len(app.lines("worker-calls.jsonl")) == 1, "duplicate publish reached worker")
    app.click(center(wait_buttons[0]))  # Wait for publishing
    stays(app.alive, "app while waiting", 2)
    check(not (app.fixture / "worker-cleaned").exists(), "worker cleaned before its outcome")
    for count in (1, 2):  # both selected cells run to their durable outcome
        (app.fixture / f"worker-{count}-release").touch()
    code = app.wait_exit(60)
    check(code == 0, f"exit {code}")
    check((app.fixture / "worker-cleaned").exists(), "worker cleanup not recorded before exit")
    check(not Path(f"/proc/{worker}").exists(), "worker outlived the app")
    sent = [c["uuid"] for c in app.lines("worker-calls.jsonl")]
    check(len(sent) == 2 and len(set(sent)) == 2 and
          all(da(app.row(uuid))["state"] == "published_or_scheduled" for uuid in sent),
          "the Wait route did not finish both targets exactly once")
    # Cancel after current: the gated delivery finishes, later cells are not sent.
    app = ctx.launch("publish", fixture="cancel", settings=settings)
    navigate(app, "Calendar")
    press_publish(app)
    wait_until((app.fixture / "worker-1-started").exists, "the gated worker to start")
    app.close_window()
    wait_buttons = close_choices(app)
    app.click(center(wait_buttons[1]))
    stays(app.alive, "app while cancelling", 1)
    (app.fixture / "worker-1-release").touch()
    check(app.wait_exit(60) == 0, "cancelled close did not exit")
    check(len(app.lines("worker-calls.jsonl")) == 1, "cancel after current still sent later cells")

    def cancel_control(img):
        action = publish_button(img, enabled=False)
        return action and next((box for box in buttons(img, publish_area(img))
                                if abs(box[1] - action[1]) <= 1 and box[0] > action[0]), None)

    # Exercise the Calendar toolbar rather than the close dialog. Keep an unrelated pending
    # card gripped while the worker is held: the board must refuse to start dragging it.
    app = ctx.launch("publish", fixture="toolbar-cancel", settings=settings, size=(1440, 1000))
    navigate(app, "Calendar")
    press_publish(app)
    wait_until((app.fixture / "worker-1-started").exists, "the toolbar's gated worker to start")
    pgid = int((app.fixture / "worker-1-pgid").read_text())
    sent = app.lines("worker-calls.jsonl")[0]
    later = next(row for row in app.rows() if da(row)["state"] == "unpublished" and row["uuid"] != sent["uuid"])
    store = app.digest()
    # The worker's start marker can appear before the native window paints the held state.
    img = app.look(lambda img: cancel_control(img) and img, "the held Calendar toolbar to paint")
    check(not publish_button(img) and len(buttons(img, (0, content(img)[3], img.w, img.h))) == 3,
          "the held Calendar must disable Publish and Refresh")
    app.click(center(publish_button(img, enabled=False)))
    press_footer(app, 0)  # attempt to activate the disabled Refresh control
    palette = Palette.files(app.fixture.glob("art/*.png"))
    color = next(rgb for rgb, name in palette.name.items() if name == later["files"][0]["basename"])
    img, thumb = aim_drag(app, color)
    status = header_status(img)
    start = center(thumb)
    end = (start[0] + 45, start[1] + 5)
    app.x("mousedown", 1)
    try:
        app.look(lambda img: not card_hovered(img, thumb), "the pending card to receive the press")
        app.x("mousemove", "--window", app.wid, *end)
        img = app.look(lambda img: header_status(img) != status and img, "the active run to refuse the drag")
        check(not follows(img, end, color) and not img.boxes(DROP_FILL, board(img), 6, 6),
              "drag started during the held worker")
    finally:
        app.x("mouseup", 1)
    check(app.digest() == store and len(app.lines("worker-calls.jsonl")) == 1,
          "Refresh, dragging or duplicate Publish changed the held run")

    cancel = app.look(cancel_control, "Cancel after current in Calendar's toolbar")
    app.x("mousemove", "--window", app.wid, *center(cancel))
    app.look(lambda img: img.boxes(HOVER, area(cancel), 100, 20), "the toolbar cancel control hovered")
    app.x("click", 1)
    stays(app.alive, "app after toolbar cancellation", 1)
    check(not (app.fixture / "worker-cleaned").exists(), "cancel ended the current worker before its result")
    (app.fixture / "worker-1-release").touch()
    wait_until(lambda: (app.fixture / "worker-cleaned").exists()
               and not Path(f"/proc/{pgid}").exists(), "the current delivery and worker cleanup")
    app.look(lambda img: not cancel_control(img), "the completed toolbar cancellation")
    check(da(app.row(sent["uuid"]))["state"] == "published_or_scheduled", "current delivery was not durable")
    receipts = list((app.fixture / ".publicator/publish").glob("*/receipt.json"))
    check(len(receipts) == 1, f"unexpected receipts after cancellation: {receipts}")
    receipt = json.loads(receipts[0].read_text())
    check(receipt["applied"] and receipt["terminal"]["type"] == "scheduled"
          and receipt["terminal"]["uuid"] == sent["uuid"], "the completed delivery's receipt was not applied")
    check(app.row(later["uuid"]) == later, "toolbar cancellation changed a later delivery")
    check([call["uuid"] for call in app.lines("worker-calls.jsonl")] == [sent["uuid"]],
          "toolbar cancellation allowed an extra submit")
    close_and_wait(app)


def on_today(img):
    """The list is scrolled down and shows today's (green) outlined cell. Its week is at the
    top unless the list ends first: late in the month the scroll clamps at the bottom."""
    region, thumb = list_view(img)
    return thumb and thumb[1] > region[1] + 4 and img.boxes(TODAY, region, 60, 60)


def panel(img):
    """The Calendar's publication panel, or None while it is closed."""
    if "panel" not in img.cards:
        _, top, right, bottom = content(img)
        if right < 890:
            found = img.boxes(PANEL, content(img), 250, 140)
        else:
            found = img.boxes(PANEL, (right - 360, top, right, bottom), 250, 200)
            if found and found[0][0] == right - 360:
                # During resize the stacked layout may still be drawn for a frame.
                found = img.boxes(PANEL, content(img), 250, 200)
        img.cards["panel"] = found[0] if found else None
    return img.cards["panel"]


def below_board(img):
    return (found := panel(img)) and found[2] > 320


def toolbar(img):
    """The Calendar toolbar's buttons above the publishing controls, in reading order."""
    region, side = content(img), panel(img)
    action = publish_button(img) or publish_button(img, enabled=False)
    top = action[1] if action else region[1] + 200
    return buttons(img, (region[0], region[1], side[0] if side and not below_board(img) else region[2], top))


def board(img):
    """The Calendar board: below the toolbar, beside or above any open panel.
    A pressed choice's 2 px accent border lies outside its fill: the board starts below it.
    Probes ask for it many times per capture, and finding the panel scans the whole content
    area, so each capture keeps it: probes slower than the app miss a short-lived state."""
    if "board" not in img.cards:
        region = content(img)
        side = panel(img)
        rules = img.boxes(BOARD_RULE, region, 100, 1)
        top = rules[0][1] + 1 if rules else region[1]
        right, bottom = region[2:]
        if side:
            if below_board(img):
                bottom = side[1]
            else:
                right = side[0]
        img.cards["board"] = (region[0], top, right, bottom)
    return img.cards["board"]


def panel_fields(img, side):
    """An unsent panel's Title input and Description editor, the panel's first white boxes, and
    its Generate and Save draft, the first two buttons below the editor; None for a sent one."""
    found = inputs(img, area(side))
    if len(found) < 4:  # a sent panel has neither these nor the date and time inputs
        return None
    title, editor = found[:2]
    below = [box for box in buttons(img, area(side), 40) if box[1] > editor[1] + editor[3]]
    return title, editor, below[0], below[1]


def panel_buttons(img, side):
    """The panel's buttons in reading order, without an unsent panel's Generate and Save draft:
    Close, then its scheduling controls and actions."""
    fields = panel_fields(img, side)
    return [box for box in buttons(img, area(side), 40) if not fields or box not in fields[2:]]


def date_inputs(img, side):
    """An unsent panel's date and time inputs, its last white boxes, below Title and Description."""
    return inputs(img, area(side))[2:4]


def thumbs(img, palette):
    """Card thumbnails on the board by fixture image name (the largest box of each colour)."""
    key = ("thumbnails", palette)
    if key not in img.cards:
        img.cards[key] = dict(palette.blocks(img, board(img)))
    return img.cards[key]


def preview_in_panel(img, palette, name):
    """The panel and its large preview of `name`, once both show."""
    side = panel(img)
    big = side and [box for found, box in palette.blocks(img, area(side)) if found == name and box[2] >= 200]
    return big and (img, side, big[0])


def card_hovered(img, thumb):
    x, y, w, h = thumb
    # Probe the button's fill under the thumbnail, not its blue frame.
    return img.boxes(CARD_HOVER, (x, y + h, x + w, y + h + 18), 8, 2)


def aim_at_thumb(app, locate, what, *, target=None):
    """Aim at a thumbnail or one of its controls; confirm the target is still there after moving."""
    aimed = None

    def ready(img):
        nonlocal aimed
        if box := locate(img):
            point = center(box) if target is None else target(img, box)
            if point is None:
                return None
            if point != aimed:
                app.x("mousemove", "--window", app.wid, *point)
                aimed = point
            elif card_hovered(img, box):
                return img, box

    return app.look(ready, f"the pointer over {what}")


def select_card(app, palette, name):
    """Click `name`'s card thumbnail; return the capture, panel and its preview once open."""
    aim_at_thumb(app, lambda img: thumbs(img, palette).get(name), name)
    app.x("click", 1)
    return app.look(lambda img: preview_in_panel(img, palette, name), f"{name}'s panel")


def reveal(app, palette, names, what):
    """From the end of the board (panel closed), scroll up until every image in `names` shows
    whole, with room for its card's time line above; return that capture. Upcoming slots make
    months tall: it takes up to 30 steps of 200 px."""
    jump(app, 1.0)
    for _ in range(30):
        try:
            return app.look(lambda img: whole(img, palette, names) and img, what, 5)
        except Failure:
            pass
        region, _ = list_view(app.last)
        known = [b for b in (thumbs(app.last, palette).get(n) for n in names) if b]
        scroll_by(app, -200 if not known or min(b[1] for b in known) <= region[1] + 24 else 200)
    raise Failure(f"{what} never all in view")


def whole(img, palette, names):
    """The boxes of the images in `names`, when each shows whole in the list with room for its
    card's time line above it."""
    region, _ = list_view(img)
    shown = thumbs(img, palette)
    found = [shown.get(name) for name in names]
    return all(b and b[1] > region[1] + 24 and b[1] + b[3] < region[3] - 2 for b in found) and found


def card_top(img, thumb):
    """The time strip (#2a2a2a, #333 hovered) atop the card holding `thumb`: a frame covers the
    card's side padding, so its background does not reach around the thumbnail."""
    x, y, w, _ = thumb
    for color in (CARD, CARD_HOVER):
        for box in img.boxes(color, (x - 6, y - 30, x + w + 6, y), 20, 6):
            if box[0] <= x + 2 and box[0] + box[2] >= x + w - 2:
                return box
    return None


def card_frame(img, card):
    """Measure blue runs at the top edge of a card (its time strip), inside its rounded corners."""
    x, y, w, _ = card
    rows = [img.runs(FRAME, j, x + 6, x + w - 6) for j in range(y - 2, y + 2)]
    runs = max(rows, key=lambda runs: sum(b - a for a, b in runs))
    if not runs:
        return "none"
    if len(runs) == 1 and runs[0][1] - runs[0][0] >= w - 14:
        return "solid"
    if len(runs) >= 4 and all(b - a <= 7 for a, b in runs):
        return "dashed"
    return "partial"


def card_edge_area(img, thumb, timed=True):
    """Inset the top-edge probe from the card's rounded corners and neighbouring cards."""
    if thumb and (top := card_top(img, thumb) if timed else thumb):
        x, _, w, _ = thumb
        y = top[1]
        return x + 6, y - 4, x + w - 6, y + 1
    return None


def selected_frame(img, thumb, timed=True):
    if not (edge := card_edge_area(img, thumb, timed)):
        return False
    x0, y0, x1, y1 = edge
    return (any(img.runs(SELECTED, y, x0, x1) == [(x0, x1)] for y in range(y0, y1))
            and not any(img.runs(FRAME, y, x0, x1) for y in range(y0, y1)))


def focus_edge(img):
    """The top edge of the keyboard focus's accent outline (badge outlines are narrower). At a
    fractional y only one of its rows is the exact accent."""
    edges = img.boxes(ACCENT, board(img), 50, 1)
    # Where the outline's rows join it into one box, that box starts a row below the exact edge.
    return min(edges, key=lambda edge: edge[1]) if edges else None


def framed(edge, box, above=40):
    """Whether the focus outline's top `edge` frames `box` from at most `above` px over it. At a
    fractional scroll offset the stroke's end pixels are blends, so its exact-colour edge can
    stop a pixel or two short of the box's sides (as in moved())."""
    return bool(edge and edge[0] <= box[0] + 2 and edge[0] + edge[2] >= box[0] + box[2] - 2
                and 0 < box[1] - edge[1] < above)


def viewer_open(img):
    """The full-window viewer's black backdrop."""
    return any(box[2] >= 400 for box in img.boxes((0, 0, 0), None, 400, 300))


@story
def calendar_zone_cards_prompts_and_actual_url(ctx):
    """Configured-zone day buckets with one card per publication, exact/nearest/unknown prompts
    in the panel and the actual URL opened."""
    app = ctx.launch("calendar", size=(1100, 1500))
    entries = json.loads((app.fixture / "calendar-fixture-manifest.json").read_text())
    palette = Palette((e["basename"], e["rgb"]) for e in entries if e["rgb"])
    before = app.digest()
    now = datetime.datetime.now(KIRITIMATI)
    navigate(app, "Calendar")
    # First opening: scrolled past the history to today's week.
    app.look(on_today, "Calendar to open on today's week")
    # Zone boundary: local day 1 holds the 00:xx publications that are the previous month in UTC,
    # one card each, the two-apparition boundary row included, stacked in time order.
    local = lambda e: datetime.datetime.fromtimestamp(e["timestamp"], KIRITIMATI)
    first = sorted((e for e in entries if e["rgb"] and local(e).date() == now.date().replace(day=1)
                    and local(e).hour == 0), key=lambda e: e["timestamp"])
    check(len(first) == 3, f"day 1 holds {len(first)} fixture publications")
    check(all(datetime.datetime.fromtimestamp(e["timestamp"], datetime.timezone.utc).month != now.month
              for e in first), "fixture boundary events are not across the UTC month")
    img = reveal(app, palette, [e["basename"] for e in first], "day 1's cards")
    for e in first:
        shown = len(img.boxes(tuple(e["rgb"]), board(img), 20, 20))
        check(shown == 1, f"{e['title']} shows {shown} cards")
    boxes = [thumbs(img, palette)[e["basename"]] for e in first]
    check(all(abs(b[0] - boxes[0][0]) <= 2 for b in boxes) and [b[1] for b in boxes] == sorted(b[1] for b in boxes),
          f"day 1's cards are not one column in time order: {boxes}")
    kinds = {e["prompt"]: e for e in first}
    # Exact prompt: its long panel; the actual URL opens.
    img, side, _ = select_card(app, palette, kinds["exact"]["basename"])
    prompt = img.boxes(PROMPT_EXACT, area(side), 40, 40)
    check(prompt and prompt[0][3] > 150, f"12-line exact prompt panel missing or short: {prompt}")
    actions = buttons(img, area(side), 40)
    check(len(actions) == 2, f"exact panel shows {len(actions)} buttons: Close and Open actual URL")
    status = header_status(img)
    app.click(center(actions[1]))
    wait_until(lambda: (app.fixture / "opened-urls.log").exists(), "the URL opener")
    check((app.fixture / "opened-urls.log").read_text() == "https://example.test/calendar-actual\n",
          "wrong URL opened")
    app.look(lambda img: header_status(img) != status and img, "the opened URL's status line")
    # Nearest (amber) and unknown (a muted line under the muted file name) prompt states.
    img, side, _ = select_card(app, palette, kinds["nearest"]["basename"])
    check(img.boxes(NOTICE, area(side), 20, 20), "no nearest prompt state in the panel")
    img, side, _ = select_card(app, palette, kinds["unknown"]["basename"])
    rows = sorted({y for _, y, _, _ in img.stems(MUTED, area(side))})
    lines = [y for index, y in enumerate(rows) if index == 0 or y - rows[index - 1] > 8]
    check(len(lines) >= 2 and not img.boxes(PROMPT_EXACT, area(side), 20, 20)
          and not img.boxes(NOTICE, area(side), 20, 20), "no unknown prompt state in the panel")
    check(app.digest() == before, "the Calendar changed publications.json")
    close_and_wait(app)


@story
def calendar_cards_and_frames(ctx):
    """One card per publication, a dated plan and a two-platform delivery included: dashed while
    nothing is sent, solid once something is, dimmed without a frame once past and fully sent.
    The unsent plan’s panel offers its date controls and Delete…."""
    app = ctx.launch("calendar-plans", size=(1100, 1500))
    before = app.json_path.read_bytes()
    palette = Palette.files(app.fixture.glob("art/plan-fixture-*.png"))
    colors = {name: rgb for rgb, name in palette.name.items()}
    names = [f"plan-fixture-{index}.png" for index in range(3)]  # past sent, future plan, future mixed
    navigate(app, "Calendar")
    # Upcoming slots can push the past week out of view: bring all three in. Below the toolbar
    # the list is barely two views long, where a rail click lands on its large thumb.
    img = into_view(app, palette, names, "the past and two future cards' thumbnails")
    for name in names:
        shown = len(img.boxes(colors[name], board(img), 20, 20))
        check(shown == 1, f"{name} shows on {shown} cards")
    listed = [card_top(img, thumbs(img, palette)[name]) for name in names]
    check(all(listed), f"a thumbnail has no card above it: {listed}")
    frames = [card_frame(img, card) for card in listed]
    check(frames == ["none", "dashed", "solid"], f"unexpected Calendar frames: {frames}")
    # The 11 px time can have exact-colour strokes only a few pixels wide.
    check(img.boxes((0x77,) * 3, area(listed[0]), min_w=3), "the past sent card is not dimmed")
    img.save(ctx.root / "frames.png")

    img, side, _ = select_card(app, palette, names[1])
    actions = panel_buttons(img, side)
    check(len(actions) == 5, f"the plan's panel should offer Close, Profile, Save custom, Unschedule, "
          f"and Delete…, got {len(actions)}")
    check(app.json_path.read_bytes() == before, "inspecting the plan changed publications.json")
    img.save(ctx.root / "plan-panel.png")
    close_and_wait(app)
    check(app.json_path.read_bytes() == before, "closing the fixture changed publications.json")


# The `calendar-board` rows with artwork, in board order (all today); a missing-artwork row follows.
BOARD = [f"board-{index}-{name}.png" for index, name in
         enumerate(("not-owed", "ready", "sent", "incomplete", "failed", "unknown"))]


def paired(img, palette, minimum, pair=BOARD[:2]):
    """The pair's thumbnails (by default the day's first two) side by side, in that order, each
    at least `minimum` px wide."""
    found = thumbs(img, palette)
    a, b = found.get(pair[0]), found.get(pair[1])
    return a and b and abs(a[1] - b[1]) <= 2 and b[0] >= a[0] + a[2] and min(a[2], b[2]) >= minimum


def stacked_pair(img, palette, pair):
    """The pair's thumbnails one above the other, in that order, in one column."""
    found = thumbs(img, palette)
    a, b = found.get(pair[0]), found.get(pair[1])
    return a and b and b[1] >= a[1] + a[3] and abs(a[0] - b[0]) <= 2


def strip_height(img):
    """How far below the toolbar the Calendar's list starts: the Unscheduled strip's band."""
    return list_view(img)[0][1] - board(img)[1]


def board_loaded(app, palette):
    return app.look(lambda img: all(n in thumbs(img, palette) for n in BOARD) and img,
                    "every board card's thumbnail, without a click")


# ponytail: match only the seeded receipt's monospace glyphs in the rasterizations seen in
# replay. Use OCR if stories need arbitrary labels.
RECOVERY_GLYPHS = {
    "0": ((28, 50, 35, 35, 43, 35, 35, 50, 28), (14, 19, 17, 49, 53, 49, 17, 19, 14),
          (14, 19, 49, 33, 37, 33, 49, 19, 14), (30, 50, 35, 33, 45, 33, 35, 50, 30)),
    "4": ((4, 12, 20, 20, 36, 68, 127, 4, 4), (2, 6, 10, 10, 18, 34, 63, 2, 2)),
    "6": ((14, 16, 32, 46, 51, 33, 33, 51, 30),),
    "8": ((28, 50, 34, 34, 28, 34, 35, 35, 30), (30, 51, 49, 19, 30, 49, 33, 49, 30)),
    "9": ((30, 51, 33, 33, 51, 29, 1, 2, 28), (14, 19, 49, 49, 17, 15, 1, 19, 30)),
    "-": ((7,), (15,)),
}


def recovery_identifiers(img, box):
    """Read the 36 painted characters on each ID line, including the differing suffixes."""
    x, y, w, h = box
    ink = [[img.px(col, row)[0] < 190 for col in range(x + 4, x + w - 4)]
           for row in range(y + 4, y + min(h - 4, 120))]
    lines = list(re.finditer(r"#+", "".join("#" if any(row) else "." for row in ink)))
    found = []
    for line in lines[2:5:2]:  # heading, label, ID, label, UUID
        band = ink[line.start():line.end()]
        spans = list(re.finditer(r"#+", "".join("#" if any(col) else "." for col in zip(*band))))
        if len(spans) != 36:
            return []
        chars = []
        for span in spans:
            glyph = [sum(on << i for i, on in enumerate(reversed(row[span.start():span.end()])))
                     for row in band]
            mask = tuple(row for row in glyph if row)
            scores = [(sum((a ^ b).bit_count() for a, b in zip(mask, variant)), char)
                      for char, variants in RECOVERY_GLYPHS.items() for variant in variants
                      if len(mask) == len(variant)]
            cost, char = min(scores, default=(99, "?"))
            chars.append(char if cost <= 12 else "?")
        found.append("".join(chars))
    return found


def recovery_banner(img):
    side = panel(img)
    return side and notice(img, area(side))


def reveal_identifier_rows(app, img):
    side = panel(img)
    if below_board(img):
        # At the bottom the stacked panel shows the buttons. Drag its own thumb to expose
        # the heading and both ID rows without relying on a whole-wheel-step landing point.
        _, top, _, bottom = area(side)
        rail = (img.w - 30, top, img.w - 20, bottom)
        thumb = img.boxes(THUMB, rail, 5, 10)[0]
        x, y = center(thumb)
        dy = round(155 * thumb[3] / side[3])
        app.x("mousemove", "--window", app.wid, x, y, "mousedown", 1)
        app.x("mousemove", "--window", app.wid, x, y - dy, "mouseup", 1)
    return app.look(lambda img: (n := recovery_banner(img)) and n[0][1] > panel(img)[1] + 4
                    and n[0][3] >= 120 and img, "the recovery heading and both ID rows")


@story
def calendar_recovery_identifiers_fit_the_panel(ctx):
    for w, h in ((1440, 900), (600, 650)):
        size = f"{w}x{h}"
        app = ctx.launch("calendar-board", fixture=size, size=(w, h))
        before = app.json_path.read_bytes()
        receipt = app.fixture / ".publicator/publish/00000000-0000-4000-8000-000000000906/receipt.json"
        saved = receipt.read_bytes()
        job = json.loads(saved)["job"]
        ids = [job["attempt_id"], job["uuid"]]
        check([value[-3:] for value in ids] == ["906", "006"], "fixture needs distinct ID endings")
        navigate(app, "Calendar")
        warning = app.look(lambda img: buttons(img, publish_area(img), 240), "the recovery warning")[-1]
        app.click(center(warning))
        side = app.look(panel, "the publication panel")
        # Wheel in the padding, not the description editor (which handles its own scrolling).
        app.x("mousemove", "--window", app.wid, side[0] + 4, center(side)[1],
              "click", "--repeat", 20, "--delay", 70, 5)

        def controls(img):
            found = recovery_banner(img)
            return found and len(found[1]) == 2 and len(inputs(img, area(found[0]))) == 1 and img

        img = app.look(controls, "URL input and both recovery buttons inside the panel")
        img.save(ctx.root / f"{size}-controls.png")
        img = reveal_identifier_rows(app, img)
        img.save(ctx.root / f"{size}-identifiers.png")
        x, y, width, height = panel(img)
        check((img.w, img.h) == (w, h) and 20 <= x and x + width <= w - 20
              and y + height < h, f"panel spills outside {size}: {panel(img)}")
        check(bool(below_board(img)) == (w == 600) and (w == 600 or width <= 320),
              f"unexpected panel width for {size}: {width}")
        observed = recovery_identifiers(img, recovery_banner(img)[0])
        check(observed == ids, f"{size}: expected both complete identifiers, saw {observed}")
        check(app.json_path.read_bytes() == before and receipt.read_bytes() == saved
              and not app.lines("worker-calls.jsonl"), "inspection wrote or sent anything")
        close_and_wait(app)


@story
def calendar_board_layout_and_badges(ctx):
    """The board spans the window and shows each card's thumbnail and badges unclicked; a day
    pairs its cards when they fit (also beside the panel) and stacks them in a narrow window."""
    app = ctx.launch("calendar-board", size=(1440, 900))
    before = app.json_path.read_bytes()
    palette = Palette.files(app.fixture.glob("art/board-*.png"))
    navigate(app, "Calendar")
    img = board_loaded(app, palette)
    check(paired(img, palette, 88), f"the day's first thumbnails are not paired ≥ 88 px: {thumbs(img, palette)}")
    check(strip_height(img) < 30, f"a board without undated rows shows a {strip_height(img)} px strip")
    right = max(x + w for x, _, w, _ in img.boxes(DAY, content(img), 40, 40))
    check(right > img.w - 60, f"the month grid ends at x={right} of {img.w}")
    img.save(ctx.root / "board-1440x900.png")

    app.click(center(thumbs(img, palette)[BOARD[1]]))
    img = app.look(lambda img: preview_in_panel(img, palette, BOARD[1]) and paired(img, palette, 64) and img,
                   "the panel's preview, with the day's thumbnails still paired ≥ 64 px beside it")
    found = thumbs(img, palette)
    selected = [name for name, thumb in found.items() if selected_frame(img, thumb)]
    check(selected == [BOARD[1]] and not focus_edge(img), f"selected board frames: {selected}")
    check(card_frame(img, card_top(img, found[BOARD[0]])) == "dashed", "the other card lost its dashes")
    img.save(ctx.root / "panel-1440x900.png")
    app.resize(600, 650)

    def compact_board(img):
        if not (below_board(img) and preview_in_panel(img, palette, BOARD[1])):
            return None
        # Only today's column has cards. At a month boundary some of its six neighbours
        # are blank (PAGE); probe inside the row so they don't join the gutter below it.
        for _, y, w, h in thumbs(img, palette).values():
            if w >= 64 and h >= 38:
                mid = y + h // 2
                band = (0, mid - 6, img.w, mid + 6)
                if sum(len(img.boxes(color, band, 65, 12)) for color in (DAY, PAGE)) == 6:
                    return img

    img = app.look(compact_board, "a readable seven-day board and card above the open 600 px panel")
    img.save(ctx.root / "stacked-panel-600x650.png")
    side = panel(img)
    board_before = (img.boxes(DAY, board(img), 65, 12), thumbs(img, palette))
    app.x("mousemove", "--window", app.wid, *center(side), "click", "--repeat", 4, "--delay", 100, 5)
    img = app.look(lambda img: below_board(img) and inputs(img, area(side)) and img,
                   "the stacked panel to scroll to its editing fields")
    check((img.boxes(DAY, board(img), 65, 12), thumbs(img, palette)) == board_before,
          "scrolling the stacked panel moved the Calendar board")
    img.save(ctx.root / "stacked-panel-scrolled-600x650.png")
    app.x("mousemove", "--window", app.wid, *center(side), "click", "--repeat", 8, "--delay", 100, 4)
    app.look(lambda img: preview_in_panel(img, palette, BOARD[1]), "return to the top of the panel")
    app.resize(1440, 900)
    app.look(lambda img: not below_board(img) and preview_in_panel(img, palette, BOARD[1])
             and paired(img, palette, 64), "the original side panel and paired cards after resizing back")
    app.park()
    app.key("Escape")
    app.look(lambda img: not panel(img), "Escape to close the panel")

    app.resize(900, 900)

    img = app.look(lambda img: stacked_pair(img, palette, BOARD[:2]) and img,
                   "the day's cards stacked in a 900 px window")
    img.save(ctx.root / "narrow.png")
    check(app.json_path.read_bytes() == before, "viewing the board changed publications.json")
    close_and_wait(app)


@story
def calendar_panel_url_viewer_and_keyboard(ctx):
    """The panel: the stored URL opens, the preview opens the viewer, Escape closes the viewer
    before the panel, Tab outlines the first card and Enter opens it;
    publications.json never changes."""
    app = ctx.launch("calendar-board", size=(1440, 900))
    before = app.json_path.read_bytes()
    palette = Palette.files(app.fixture.glob("art/board-*.png"))
    navigate(app, "Calendar")
    board_loaded(app, palette)
    img, side, preview = select_card(app, palette, BOARD[2])
    check(selected_frame(img, thumbs(img, palette).get(BOARD[2])) and not focus_edge(img),
          "the sent card must show the selection frame instead of its blue delivery frame")
    actions = buttons(img, area(side), 40)
    check(len(actions) == 2, f"the sent card's panel shows {len(actions)} buttons: Close and Open actual URL")
    status = header_status(img)
    app.click(center(actions[1]))
    wait_until(lambda: (app.fixture / "opened-urls.log").exists(), "the URL opener")
    check((app.fixture / "opened-urls.log").read_text() == "https://example.test/board-sent\n",
          "wrong URL opened")
    app.look(lambda img: header_status(img) != status, "the opened URL's status line")

    app.click(center(preview))
    app.look(viewer_open, "the viewer over the whole window")
    app.key("Escape")
    app.look(lambda img: not viewer_open(img) and panel(img), "Escape to close only the viewer")
    app.park()
    app.key("Escape")
    img = app.look(lambda img: not panel(img) and img, "a second Escape to close the panel")
    check(not focus_edge(img), "a card is outlined before any Tab")

    app.key("Tab")
    img = app.look(lambda img: focus_edge(img) and img, "Tab to outline a card")
    edge, first = focus_edge(img), thumbs(img, palette)[BOARD[0]]
    check(framed(edge, first), f"Tab outlined {edge}, not the first card in board order {first}")
    img.save(ctx.root / "focused.png")
    app.key("Return")
    img, side, _ = app.look(lambda img: preview_in_panel(img, palette, BOARD[0]),
                            "Enter to open the focused card's panel")
    check(app.json_path.read_bytes() == before, "the Calendar changed publications.json")
    close_and_wait(app)


def unschedule_four(rows):
    """Takes the date off the gallery's first four titled pinned rows: platformless, they show
    in the Unscheduled strip, and pinned, no repack dates them."""
    for row in [row for row in rows if row.get("scheduleIsManual") and row["title"]][:4]:
        row.pop("apparitionTimestampIfDifferentThanSubmission")


def in_strip(img, palette):
    """The images in the Unscheduled strip, above the board's first day cell, by name."""
    days = img.boxes(DAY, board(img), 40, 40)
    top = min((y for _, y, _, _ in days), default=img.h)
    return {name: box for name, box in thumbs(img, palette).items() if box[1] + box[3] < top}


def strip_card(app, palette, name, gone=()):
    """Select `name`'s card once it shows in the strip and the cards in `gone` have left it;
    return the capture, panel and its preview."""
    app.look(lambda img: name in (shown := in_strip(img, palette)) and not set(gone) & shown.keys(),
             f"{name}'s card in the strip")
    return select_card(app, palette, name)


@story
def calendar_panel_custom_profile_refresh_and_persistence(ctx):
    """In the panels of Unscheduled strip cards: Save custom pins the exact wall time in
    Europe/Paris; Backspace, the arrows, Space, Tab and Enter typed in the date field leave the
    panel and the card focus alone; a profile queues the card on that profile's Saturday 09:00;
    Refresh discards typed input and shows an external edit; Save custom with nothing typed
    writes nothing; the dates persist across a restart."""
    app = ctx.launch("gallery")
    app.edit_rows(unschedule_four)
    close_and_wait(app)
    app = ctx.launch("gallery", size=(1100, 1500))
    palette = Palette.manifest(app.fixture / "gallery-fixture-manifest.json")
    strip = [row for row in app.rows() if "apparitionTimestampIfDifferentThanSubmission" not in row]
    check(len(strip) == 4, f"{len(strip)} undated gallery rows")
    names = [row["files"][0]["basename"] for row in strip]
    navigate(app, "Calendar")
    # Custom wall time in the configured zone (Europe/Paris).
    img, side, _ = strip_card(app, palette, names[0])
    date, time_ = date_inputs(img, side)
    type_into(app, date, "2031-02-03")
    type_into(app, time_, "04:05")
    controls = panel_buttons(app.shot(), side)  # Close, Profile, Save custom, …
    check(len(controls) >= 3, f"the panel shows {len(controls)} buttons")
    app.click(center(controls[2]))
    wanted = int(datetime.datetime(2031, 2, 3, 4, 5, tzinfo=PARIS).timestamp())
    row = saved(app, strip[0]["uuid"], "custom wall time saved", lambda row: schedule_of(row) == wanted)
    check(row["scheduleIsManual"], "the custom date is not locked")
    app.look(lambda img: preview_in_panel(img, palette, names[0]), "the panel after the save")
    app.last.save(ctx.root / "custom.png")
    # Keys typed in the date field stay in it: the panel stays and no card gets the focus.
    img, side, _ = strip_card(app, palette, names[1], gone=names[:1])
    date = date_inputs(img, side)[0]
    focus, digest = focus_edge(img), app.digest()
    app.click((date[0] + 8, date[1] + date[3] // 2))
    app.key("BackSpace", "Left", "Right", "space", "Tab", "Return")
    stays(lambda: preview_in_panel(app.shot(), palette, names[1]) and focus_edge(app.last) == focus,
          "the panel and card focus while typing in the date field")
    app.last.save(ctx.root / "typed.png")
    check(app.digest() == digest, "typing in the date field wrote publications.json")
    # A profile: the named profile's next Saturday 09:00 in Paris, unlocked.
    img, side, _ = strip_card(app, palette, names[2])
    choose(app, panel_buttons(img, side)[1], 1, 2)
    row = saved(app, strip[2]["uuid"], "profile saved",
                lambda row: row.get("scheduleProfile") == "Weekend morning")
    local = datetime.datetime.fromtimestamp(schedule_of(row), PARIS)
    check((local.weekday(), local.hour, local.minute) == (5, 9, 0), f"profile scheduled {local}")
    check(not row["scheduleIsManual"], "the profile left the card locked")
    # Refresh shows an external edit and discards unsaved custom input.
    img, side, _ = strip_card(app, palette, names[3], gone=names[2:3])
    img.save(ctx.root / "profile.png")
    date = date_inputs(img, side)[0]
    text = (date[0] + 3, date[1] + 3, date[2] - 6, date[3] - 6)  # inside its focus border
    pristine = crop(img, text)
    x, y, w, h = panel_fields(img, side)[0]
    # The long saved title paints ink here; an empty input's short placeholder does not.
    title_tail = (x + 65, y + 5, w - 75, h - 10)
    check(not clear(img, title_tail, WHITE), "the saved title does not reach the probe")
    type_into(app, date, "2032-12-31")
    app.look(lambda img: crop(img, text) != pristine, "typed custom date")
    other = next(row for row in app.rows() if row["apparitions"] and not is_delivered(row))
    shifted = schedule_of(other) + 7 * 86400

    def edit_external(rows):
        by_uuid = {row["uuid"]: row for row in rows}
        by_uuid[other["uuid"]]["apparitionTimestampIfDifferentThanSubmission"] = shifted
        by_uuid[strip[3]["uuid"]]["title"] = ""

    app.edit_rows(edit_external)
    external = app.digest()
    press_footer(app, 0)

    def refreshed(img):
        # Clearing custom input precedes the reload. Wait for the external title and
        # loaded preview in the actual capture used to locate Save custom.
        found = preview_in_panel(img, palette, names[3])
        if found and clear(img, title_tail, WHITE) and crop(img, text) == pristine:
            return panel_buttons(img, found[1])[2]

    save = app.look(refreshed, "Refresh to show the cleared title and discard the date")
    x, y, _, h = save
    app.x("mousemove", "--window", app.wid, *center(save))
    app.look(lambda img: refreshed(img) == save and img.px(x + 4, y + h // 2) == HOVER,
             "the refreshed Save custom button under the pointer")
    app.x("click", 1)
    stays(lambda: app.digest() == external, "publications.json after Save custom without input")
    close_and_wait(app)
    # Restart: saved dates persist and the external edit is not reverted.
    app = ctx.launch("gallery")
    check(schedule_of(app.row(strip[0]["uuid"])) == wanted, "custom date lost on restart")
    check(schedule_of(app.row(other["uuid"])) == shifted, "external edit lost")
    close_and_wait(app)


# The `calendar-slots` images by role (see `calendar_slots_fixture`), in stored order.
SLOTS = {name: f"slots-{index}-{name}.png" for index, name in enumerate(
    ("full-queue", "full-locked", "custom", "partly", "over-1", "over-2", "over-3",
     "unscheduled-1", "unscheduled-2"), 1)}
FULL = [SLOTS["full-locked"], SLOTS["full-queue"]]  # place order: the locked row first
WEEK = FULL + [SLOTS["custom"], SLOTS["partly"]]
OVER = [SLOTS[f"over-{n}"] for n in (1, 2, 3)]
STRIP = [SLOTS["unscheduled-1"], SLOTS["unscheduled-2"]]


def dashed_edges(img, region):
    """Horizontal dashed edges (x0, x1, y) in `region`: six or more short frame dashes 8 px
    apart in a row, as `DashedFrame` paints a top or bottom edge."""
    x0, y0, x1, y1 = clip(region, img)
    edges = []
    for y in range(y0, y1):
        runs = [run for run in img.runs(FRAME, y, x0, x1) if run[1] - run[0] <= 7]
        start = 0
        for index in range(1, len(runs) + 1):
            if index == len(runs) or runs[index][0] - runs[index - 1][1] > 4:
                if index - start >= 6:
                    edges.append((runs[start][0], runs[index - 1][1], y))
                start = index
    return edges


def free_places(img, region, inside=(DAY,)):
    """Free slot places (x, y, w, h) in `region`: dashed frames 120 px tall (the tallest
    thumbnail) around the day's own background, where a pending card shows its own; during a
    drag, `inside` can name the fills of those it may drop on."""
    edges = dashed_edges(img, region)
    found = []
    for x0, x1, y in edges:
        bottom = any(abs(e[0] - x0) <= 2 and abs(e[1] - x1) <= 2 and abs(e[2] - y - 118) <= 2 for e in edges)
        if not bottom or any(abs(f[0] - x0) <= 3 and abs(f[1] - y) <= 3 for f in found):
            continue
        if img.px((x0 + x1) // 2, y + 12) in inside:
            found.append((x0 - 3, y, x1 - x0 + 6, 120))
    return found


def day_cell(img, box):
    """The day cell (its background's box) holding `box`'s centre."""
    x, y = center(box)
    cells = [cell for cell in img.boxes(DAY, board(img), 40, 40) if within((x, y, 0, 0), area(cell))]
    check(cells, f"no day cell holds {box}")
    return cells[0]


def week_cell(img, cell, offset):
    """The day cell `offset` days after `cell` in its week row."""
    x = center(cell)[0] + offset * cell[2]
    found = [c for c in img.boxes(DAY, board(img), 40, 40)
             if abs(c[1] - cell[1]) <= 2 and c[0] <= x <= c[0] + c[2]]
    check(found, f"no day cell {offset} days after {cell}")
    return found[0]


def outlined(img, palette, name):
    """Whether the focus outline frames `name`'s card; None while that card is not wholly in view
    (in the strip above the list, or inside the list)."""
    box, edge = thumbs(img, palette).get(name), focus_edge(img)
    top, bottom = list_view(img)[0][1::2]
    if not box or not (box[1] + box[3] < top or top + 2 < box[1] and box[1] + box[3] < bottom - 2):
        return None
    return framed(edge, box)


@story
def calendar_slots_places_and_range(ctx):
    """Each upcoming slot shows `HH:MM profile`, then its places: the full slot's locked card
    left of its queue card, one free dashed place beside the partly free slot's card, two in
    the fully free slot, three cards and no free place over capacity, a custom-dated card with
    its own time above the full slot. The long profile name wraps inside its day, the month
    after the last publication shows only free slots, and the full slot pairs ≥ 88 px (≥ 64 px
    beside the panel) and stacks at 900 px. publications.json never changes."""
    app = ctx.launch("calendar-slots", size=(1440, 900))
    before = app.json_path.read_bytes()
    palette = Palette.files(app.fixture.glob("art/slots-*.png"))
    navigate(app, "Calendar")
    img = reveal(app, palette, WEEK, "week W's cards")
    found = thumbs(img, palette)
    check(paired(img, palette, 88, FULL), f"the full slot is not locked-then-queue, paired ≥ 88 px: {found}")
    custom, locked = found[SLOTS["custom"]], found[SLOTS["full-locked"]]
    check(custom[1] + custom[3] < locked[1] and card_top(img, custom),
          f"the 15:30 card {custom} is not above the full slot {locked} with its own time")
    tuesday = day_cell(img, locked)
    check(day_cell(img, custom) == tuesday, "the 15:30 card is not on the full slot's day")
    check(not free_places(img, area(tuesday)), "the full slot shows a free place")
    thursday, saturday = week_cell(img, tuesday, 2), week_cell(img, tuesday, 4)
    check(day_cell(img, found[SLOTS["partly"]]) == thursday, "the partly free card is not on Thursday")
    partly, free = free_places(img, area(thursday)), free_places(img, area(saturday))
    check(len(partly) == 1 and len(free) == 2, f"free places: Thursday {partly}, Saturday {free}")
    # Both headers start at their cell's top: the wrapped long name pushes its places lower.
    check(partly[0][1] >= free[0][1] + 10, f"Thursday's long header does not wrap: {partly} vs {free}")
    check(abs(thursday[2] - tuesday[2]) <= 2 and abs(saturday[2] - tuesday[2]) <= 2,
          f"day widths differ: {tuesday}, {thursday}, {saturday}")
    img.save(ctx.root / "slots-week.png")

    app.click(center(free[0]))
    app.park()
    stays(lambda: not panel(app.shot()), "the board after clicking a free place", 2)

    img = reveal(app, palette, OVER, "the over-capacity slot's cards")
    over = day_cell(img, thumbs(img, palette)[OVER[0]])
    check(all(day_cell(img, thumbs(img, palette)[n]) == over for n in OVER), "the three cards are not one day's")
    check(not free_places(img, area(over)), "the over-capacity slot shows a free place")
    img.save(ctx.root / "over-capacity.png")

    jump(app, 1.0)
    img = app.look(lambda img: len({c[1] for c in img.boxes(DAY, list_view(img)[0], 40, 40)}) >= 2 and img,
                   "the last month's weeks")
    region = list_view(img)[0]
    rows = sorted({c[1] for c in img.boxes(DAY, region, 40, 40)})
    last_weeks = (region[0], rows[-2], region[2], region[3])
    check(not palette.blocks(img, last_weeks), "the month after the last publication shows a card")
    check(len(free_places(img, last_weeks)) >= 2, "the month after the last publication shows no free slot")
    img.save(ctx.root / "next-month.png")

    img = reveal(app, palette, WEEK, "week W's cards again")
    app.click(center(thumbs(img, palette)[FULL[0]]))
    img = app.look(lambda img: preview_in_panel(img, palette, FULL[0]) and paired(img, palette, 64, FULL) and img,
                   "the full slot paired ≥ 64 px beside the panel")
    img.save(ctx.root / "panel.png")
    app.park()
    app.key("Escape")
    app.look(lambda img: not panel(img), "Escape to close the panel")

    app.resize(900, 900)
    img = reveal(app, palette, FULL, "the full slot at 900 px")
    check(stacked_pair(img, palette, FULL), f"the full slot does not stack at 900 px: {thumbs(img, palette)}")
    img.save(ctx.root / "narrow.png")
    check(app.json_path.read_bytes() == before, "viewing the slots changed publications.json")
    close_and_wait(app)


@story
def calendar_unscheduled_strip_and_keyboard(ctx):
    """The undated publications show in a strip above the months that stays while they scroll;
    Tab visits the strip first, then the board's cards, never a free place, and Enter opens the
    focused card. A board without undated rows has no strip. publications.json never changes."""
    app = ctx.launch("calendar-slots", size=(1440, 900))
    before = app.json_path.read_bytes()
    palette = Palette.files(app.fixture.glob("art/slots-*.png"))
    navigate(app, "Calendar")

    def strip(img):
        found = [thumbs(img, palette).get(name) for name in STRIP]
        top = list_view(img)[0][1]
        return all(box and box[1] + box[3] < top for box in found) and found

    shown = app.look(strip, "the strip's thumbnails above the months")
    check(shown[0][0] + shown[0][2] < shown[1][0] and abs(shown[0][1] - shown[1][1]) <= 2,
          f"the strip's cards are not one row in stored order: {shown}")
    app.last.save(ctx.root / "strip.png")
    jump(app, 1.0)
    app.look(lambda img: strip(img) == shown and list_view(img)[1], "the strip in place after scrolling")
    app.last.save(ctx.root / "strip-scrolled.png")

    app.park()
    app.key("Tab")
    img = app.look(lambda img: focus_edge(img) and img, "Tab to outline a card")
    edge, first = focus_edge(img), thumbs(img, palette)[STRIP[0]]
    check(framed(edge, first), f"Tab outlined {edge}, not the first strip card {first}")
    img.save(ctx.root / "strip-focused.png")
    app.key("Return")
    app.look(lambda img: preview_in_panel(img, palette, STRIP[0]), "Enter to open the strip card's panel")
    app.last.save(ctx.root / "strip-panel.png")
    app.park()
    app.key("Escape")
    app.look(lambda img: not panel(img), "Escape to close the panel")

    # The rest of the order, with the board's week W in view: strip, then dates, then places.
    reveal(app, palette, WEEK, "week W's cards")
    order = [STRIP[1], SLOTS["custom"]] + FULL + [SLOTS["partly"]] + OVER
    seen = 0
    for name in order:
        app.key("Tab")
        img = app.look(lambda img: outlined(img, palette, name) is not False and img, f"Tab to outline {name}")
        edge = focus_edge(img)
        check(not (edge and any(abs(f[0] - edge[0]) <= 3 and abs(f[1] - edge[1]) <= 3
                                for f in free_places(img, board(img)))), f"Tab outlined a free place at {edge}")
        seen += bool(outlined(img, palette, name))
    check(seen >= 6, f"Tab outlined only {seen} cards in view")

    # The last card now leads to the two editable bulk controls, not directly back to the strip.
    # Publish ready is disabled in this fixture (nothing selected), so it adds no stop.
    bulk = app.look(lambda img: len(cells := checkboxes(img, publish_area(img))) == 2 and cells,
                    "both editable bulk checkboxes before Tab")
    for (box, _), platform in zip(bulk, ("DeviantArt", "SubscribeStar")):
        x, y = center(box)
        app.key("Tab")
        app.look(lambda img: any(a <= x < a + w and abs(y - b) <= 16
                                 for a, b, w, _ in img.boxes(ACCENT, publish_area(img), 100, 1)),
                 f"Tab to outline Tick all {platform}")
    app.key("Tab")
    app.look(lambda img: outlined(img, palette, STRIP[0]), "Tab wraps back to the first strip card")
    check(app.json_path.read_bytes() == before, "the strip and keyboard changed publications.json")
    close_and_wait(app)

    other = ctx.launch("calendar-board", fixture="board", size=(1440, 900))
    navigate(other, "Calendar")
    img = board_loaded(other, Palette.files(other.fixture.glob("art/board-*.png")))
    check(strip_height(img) < 30, f"calendar-board shows a {strip_height(img)} px strip")
    img.save(ctx.root / "no-strip.png")
    close_and_wait(other)


@story
def calendar_selected_frame_follows_panel(ctx):
    """Click from board to strip, retain the unfocused frame through Refresh, then Close it."""
    app = ctx.launch("calendar-slots", size=(1440, 900))
    palette = Palette.files(app.fixture.glob("art/slots-*.png"))
    navigate(app, "Calendar")
    board_name, strip_name = SLOTS["custom"], STRIP[0]
    reveal(app, palette, WEEK, "week W's cards")
    img, _, _ = select_card(app, palette, board_name)
    check(selected_frame(img, thumbs(img, palette).get(board_name)), "board card is not framed")
    img, side, _ = strip_card(app, palette, strip_name)
    check(selected_frame(img, thumbs(img, palette).get(strip_name), timed=False) and not focus_edge(img),
          "the strip card did not take the unfocused selection frame")
    edge = card_edge_area(img, thumbs(img, palette).get(board_name))
    check(edge and dashed_edges(img, edge), "the previous board card did not get its dashes back")

    # An external title change proves the reload landed; a pre-Refresh capture cannot pass.
    x, y, w, h = panel_fields(img, side)[0]
    title_tail = (x + 65, y + 5, w - 75, h - 10)
    check(not clear(img, title_tail, WHITE), "the old title does not reach the reload probe")
    uuid = by_name(app)[strip_name]["uuid"]

    def blank_title(rows):
        next(row for row in rows if row["uuid"] == uuid)["title"] = ""

    app.edit_rows(blank_title)
    external = app.digest()
    press_footer(app, 0)
    img = app.look(lambda img: preview_in_panel(img, palette, strip_name) and clear(img, title_tail, WHITE)
                   and selected_frame(img, thumbs(img, palette).get(strip_name), timed=False) and img,
                   "the reloaded panel and white strip frame")
    app.click(center(panel_buttons(img, panel(img))[0]))

    def closed(img):
        edge = card_edge_area(img, thumbs(img, palette).get(strip_name), timed=False)
        return (not panel(img) and edge and dashed_edges(img, edge)
                and not img.boxes(SELECTED, board(img), 50, 1))

    app.look(closed, "Close to restore the strip card's dashed delivery frame")
    check(app.digest() == external, "inspecting the frames changed publications.json")
    close_and_wait(app)


# The `calendar-drag` images by role (see `calendar_drag_fixture`), in stored order.
DRAG = {name: f"drag-{index}-{name}.png" for index, name in enumerate(
    ("first-1", "first-2", "thursday-first", "queue-1", "queue-2", "locked", "queue-3", "queue-4",
     "unscheduled"), 1)}
WEEKLY = 7 * 86400  # Kiritimati has no daylight saving: a profile's slots are a week apart


def follows(img, point, color):
    """The dragged card's copy shows its image below and right of the pointer at `point`."""
    return img.px(point[0] + 30, point[1] + 30) == color


def over(img, point):
    """The drop target under the pointer at `point` shows its brighter fill."""
    x, y = point
    return bool(img.boxes(DROP_OVER, (x - 70, y - 90, x + 70, y + 90), 6, 6))


def aim_drag(app, color):
    return aim_at_thumb(app, lambda img: max(img.boxes(color, board(img), 6, 6),
                                            key=lambda box: box[2] * box[3], default=None),
                        "the dragged card")


def drag(app, start, end, color, onto=True, release=True, *, fixed_target=False):
    _, thumb = aim_drag(app, color)
    now = center(thumb)
    if onto and not fixed_target:
        # A late wheel step moves the source and another day/slot together, not the strip.
        end = (end[0] + now[0] - start[0], end[1] + now[1] - start[1])
    return drag_from_thumb(app, thumb, end, color, onto, release)


def drag_from_thumb(app, thumb, end, color, onto=True, release=True):
    """Drag from an already hovered card. Confirm down, then copy and target, before release."""
    def move(point):
        app.x("mousemove", "--window", app.wid, *point)

    start = center(thumb)
    path = [(start[0] + (end[0] - start[0]) * step // 8, start[1] + (end[1] - start[1]) * step // 8)
            for step in range(1, 9)]
    # The first move starts the drag; the copy shows from a later one, so nudge until it does.
    nudges = [path[0], (path[0][0] + 1, path[0][1])]

    def started():
        nudges.append(nudges.pop(0))
        move(nudges[0])
        time.sleep(0.1)
        return follows(app.shot(), nudges[0], color)

    app.x("mousedown", 1)
    try:
        # Pressed cards lose the hover fill. Do not send motion while Iced may still be
        # processing the press at the cursor's latest position.
        app.look(lambda img: img.px(*start) == color and not card_hovered(img, thumb),
                 "the source card to render pressed")
        wait_until(started, "the dragged card's copy at the pointer")
        for point in path[1:]:
            move(point)
            time.sleep(0.05)
        img = app.look(lambda img: follows(img, end, color) and (not onto or over(img, end)) and img,
                       "the copy at the drop point" + (" over a target" if onto else ""))
    except Failure:
        app.x("mouseup", 1)  # a held button would break the next story's clicks
        raise
    if release:
        app.x("mouseup", 1)
    return img


def drag_fixture(ctx, size=(1440, 1500)):
    """The `calendar-drag` scenario on the Calendar; its palette and its colours by name."""
    app = ctx.launch("calendar-drag", size=size)
    palette = Palette.files(app.fixture.glob("art/drag-*.png"))
    navigate(app, "Calendar")
    return app, palette, {name: rgb for rgb, name in palette.name.items()}


def by_name(app):
    return {row["files"][0]["basename"]: row for row in app.rows()}


def moved(img, palette):
    """The images whose card shows the moved outline along its top edge."""
    edges = img.boxes(MOVED, board(img), 50, 1)
    # The rounded stroke may lose an exact-colour pixel or two at the corners.
    return {name for name, (x, y, w, _) in thumbs(img, palette).items()
            if any(e[0] <= x + 2 and e[0] + e[2] >= x + w - 2 and 0 < y - e[1] < 40 for e in edges)}


def into_view(app, palette, names, what):
    """Like `reveal`, but a mouse wheel step scrolls as far whatever the scrollbar thumb's size,
    where a rail click lands on the large thumb of a list barely two views long. A drag starts
    from what the capture shows, so the images must also stay put for two captures in a row,
    each after a pointer nudge: a wheel scroll can stall until the next input event, and every
    card in view must show its thumbnail."""
    jump(app, 1.0)
    region, thumb = list_view(app.shot())
    nudges = [(region[0] + 30, (region[1] + region[3]) // 2), (region[0] + 31, (region[1] + region[3]) // 2)]
    shown = []

    def settled():
        nudges.append(nudges.pop(0))
        app.x("mousemove", "--window", app.wid, *nudges[0])
        time.sleep(0.3)
        img = app.shot()
        # A card still loading its thumbnail grows when it loads, shifting the cards below it.
        boxes = not loading(img, palette) and whole(img, palette, names)
        shown[:] = [boxes] + shown[:1]
        return boxes and shown[1:] == [boxes] and img

    for _ in range(25):
        shown.clear()  # only captures after the last wheel step count
        try:  # a probe of this capture size takes seconds: leave room for two
            return wait_until(settled, what, 12)
        except Failure:
            pass
        region, thumb = list_view(app.last)
        found = [thumbs(app.last, palette).get(n) for n in names]
        # From the end, a card not seen yet is above.
        up = not all(found) or min(b[1] for b in found) <= region[1] + 24
        app.x("mousemove", "--window", app.wid, *nudges[0], "click", 4 if up else 5)
        try:  # the app can take a second or two to apply the wheel
            app.look(lambda img: list_view(img)[1] != thumb, "the wheel to scroll the list", 5)
        except Failure:
            pass  # at the list's end
    raise Failure(f"{what} never all in view")


def outlined_moves(app, palette, names, kept, what):
    """Bring `names` and `kept` into view; return the capture once exactly `names` among them
    show the moved outline."""
    into_view(app, palette, names + kept, what)
    return app.look(lambda img: (found := moved(img, palette)) >= set(names)
                    and not found & set(kept) and img, what)


def muted(img, thumb):
    """Muted grey pixels, anti-aliased included, in the badges under `thumb`: the lock badge
    adds its outline and text to SubscribeStar's off badge, the only other muted one. Badges
    sit at fractional positions, so count rather than trace them."""
    x, y, w, h = thumb
    pixels = crop(img, (x - 4, y + h, w + 8, 40))
    return sum(pixels[i] == pixels[i + 1] == pixels[i + 2] and 0x50 <= pixels[i] <= MUTED[0]
               for i in range(0, len(pixels), 3))


def free_below(img, card, what):
    """The first free place in `card`'s day column below its day: the next slot of that
    profile with one."""
    cell = day_cell(img, card)
    below = [p for p in free_places(img, board(img))
             if p[1] > cell[1] + cell[3] and cell[0] <= center(p)[0] <= cell[0] + cell[2]]
    check(below, f"no {what} in view below {cell}")
    return min(below, key=lambda p: (p[1] // 8, p[0]))


def saved(app, uuid, what, changed):
    """Wait until the stored row `uuid` satisfies `changed`; return it."""
    return wait_until(lambda: changed(row := app.row(uuid)) and row, what)


@story
def calendar_selected_and_moved_frames_today(ctx):
    """Capture the selected and moved cards side by side, with ordinary frames on today's date."""
    app = ctx.launch("calendar-frame-comparison", size=(1440, 900))
    palette = Palette.files(app.fixture.glob("art/board-*.png"))
    navigate(app, "Calendar")
    img = app.look(lambda img: all(n in thumbs(img, palette) for n in BOARD[:4]) and img,
                   "today's three cards and tomorrow's source card")
    shown = thumbs(img, palette)
    normal, source, sent, selected = BOARD[:4]
    row = by_name(app)[source]
    cell = day_cell(img, shown[selected])
    # The third card has an empty place to its right, below the first row's sent card.
    target = center(shown[sent])[0], center(shown[selected])[1]
    check(within((*target, 0, 0), area(cell)), "no day drop target beside the third card")
    drag(app, center(shown[source]), target, file_color(app.fixture / "art" / source))
    saved(app, row["uuid"], "the source moved to today", lambda after: schedule_of(after) == schedule_of(row) - 86400)
    app.look(lambda img: source in moved(img, palette), "the moved outline after the glide")
    img, _, _ = select_card(app, palette, selected)
    shown = thumbs(img, palette)
    check(paired(img, palette, 64, [selected, source]), "the selected and moved cards are not paired")
    check(selected_frame(img, shown[selected]) and source in moved(img, palette),
          "selection and move must have distinct frames")
    check(any(all(within(shown[name], area(day)) for name in BOARD[:4])
              for day in img.boxes(TODAY, board(img), 60, 60)), "the comparison is not inside today's green border")
    check([card_frame(img, card_top(img, shown[name])) for name in (normal, sent)] == ["dashed", "solid"],
          "the ordinary blue frames did not survive the move and selection")
    png = ctx.root / "calendar-frame-comparison.png"
    img.save(png)
    close_and_wait(app)
    if os.environ.get("GITHUB_ACTIONS") == "true":
        # The workflow uploads files only on failure. Keep this fake-fixture capture on success too.
        encoded = base64.b64encode(png.read_bytes()).decode("ascii")
        print("::group::Calendar frame comparison PNG")
        for start in range(0, len(encoded), 3000):
            print("calendar-frame-png: " + encoded[start:start + 3000])
        print("::endgroup::", flush=True)


@story
def calendar_drag_cascade_keeps_the_locked_card(ctx):
    """(a) A queue card dropped on an earlier occupied place takes that place; the queue cards
    after it move one place later, and each card whose date changed shows the moved outline and
    the header sums the move up. (b) The locked card in that range keeps its date and shows no
    outline, nor does the queue card that stays."""
    app, palette, colors = drag_fixture(ctx)
    q1, q2, q3, q4, locked = (DRAG[n] for n in ("queue-1", "queue-2", "queue-3", "queue-4", "locked"))
    before = by_name(app)
    img = into_view(app, palette, [q1, q4], "the queue's first and last cards")
    status, found = header_status(img), thumbs(img, palette)
    drag(app, center(found[q4]), center(found[q1]), colors[q4])
    saved(app, before[q4]["uuid"], "queue-4 saved in queue-1's place",
          lambda row: schedule_of(row) == schedule_of(before[q1]))
    after = by_name(app)
    for name, place in ((q2, locked), (q3, q4)):
        check(schedule_of(after[name]) == schedule_of(before[place]), f"{name} is not where {place} was")
    for name in (q1, locked):
        check(after[name] == before[name], f"{name} changed")
    img = outlined_moves(app, palette, [q4, q2, q3], [q1, locked], "the moved cards outlined")
    check(header_status(img) != status, "the header shows no move summary")
    img.save(ctx.root / "cascade.png")
    close_and_wait(app)


@story
def calendar_drag_cascade_glides_into_place(ctx):
    """The cascade's moved cards glide into place: once the store is written, the still after
    the glide shows the moved outline on exactly the cards whose stored date changed, each
    image once (no copy left over), and cards on one local day in one day cell, others apart."""
    app, palette, colors = drag_fixture(ctx)
    q1, q2, q3, q4, locked = (DRAG[n] for n in ("queue-1", "queue-2", "queue-3", "queue-4", "locked"))
    before = by_name(app)
    img = into_view(app, palette, [q1, q4], "the queue's first and last cards")
    found = thumbs(img, palette)
    drag(app, center(found[q4]), center(found[q1]), colors[q4])
    saved(app, before[q4]["uuid"], "queue-4 saved in queue-1's place",
          lambda row: schedule_of(row) == schedule_of(before[q1]))
    after = by_name(app)
    for name, place in ((q2, locked), (q3, q4)):
        check(schedule_of(after[name]) == schedule_of(before[place]), f"{name} is not where {place} was")
    for name in (q1, locked):
        check(after[name] == before[name], f"{name} changed")
    changed = {name for name in DRAG.values() if schedule_of(after[name]) != schedule_of(before[name])}
    shown = []

    def still():  # the markers show, every card in view has its thumbnail back, two captures agree
        img = app.shot()
        seen = (moved(img, palette), thumbs(img, palette))
        shown[:] = [seen] + shown[:1]
        return (seen[0] and {q1, q2, q3, q4, locked} <= seen[1].keys() and not loading(img, palette)
                and shown[1:] == [seen] and img)

    img = wait_until(still, "the still after the glide")
    marked, found = moved(img, palette), thumbs(img, palette)
    check(marked == changed & found.keys() and {q2, q3, q4} <= marked,
          f"outlined {sorted(marked)}, but the stored dates of {sorted(changed)} changed")
    for rgb, name in palette.name.items():  # counted as `thumbs` finds them: a card cut by the
        count = len(img.boxes(rgb, None, 6, 6))  # list's edge shows a sliver of its image
        check(count <= 1 and (count or name not in found), f"{name} shows {count} times")
    local = lambda name: datetime.datetime.fromtimestamp(schedule_of(after[name]), KIRITIMATI).date()
    _, top, _, bottom = list_view(img)[0]
    # Wholly in the list: the strip is above it, and an edge cuts a card's day cell short.
    dated = [name for name, box in found.items() if top < box[1] and box[1] + box[3] < bottom]
    for a, b in ((a, b) for i, a in enumerate(dated) for b in dated[i + 1:]):
        check((day_cell(img, found[a]) == day_cell(img, found[b])) == (local(a) == local(b)),
              f"{a} and {b} share a day cell unlike their days {local(a)} and {local(b)}")
    img.save(ctx.root / "glided.png")
    close_and_wait(app)


@story
def calendar_drag_onto_a_day_without_a_slot(ctx):
    """(c) A queue card dropped on an upcoming day without a slot gets a locked custom date on
    that day at its own time of day, and the moved outline."""
    app, palette, colors = drag_fixture(ctx)
    q3, locked = DRAG["queue-3"], DRAG["locked"]
    before = by_name(app)
    img = into_view(app, palette, [q3, locked], "queue-3 in the locked card's slot")
    tuesday = day_cell(img, thumbs(img, palette)[locked])

    def beside(offset):  # Monday or Wednesday: a week row ends at its month's edge
        try:
            return week_cell(img, tuesday, offset)
        except Failure:
            return None

    offset = 1 if beside(1) else -1
    target = beside(offset)
    check(target, "neither Monday nor Wednesday beside the locked card's Tuesday is shown")
    drag(app, center(thumbs(img, palette)[q3]), center(target), colors[q3])
    row = saved(app, before[q3]["uuid"], "queue-3's custom date", lambda row: row["scheduleIsManual"])
    local = lambda row: datetime.datetime.fromtimestamp(schedule_of(row), KIRITIMATI)
    day = local(before[locked]).date() + datetime.timedelta(days=offset)
    check(local(row).date() == day and local(row).time() == local(before[q3]).time(),
          f"queue-3 is at {local(row)}, not {day} at its own time")
    img = outlined_moves(app, palette, [q3], [locked], "queue-3 outlined on its new day")
    img.save(ctx.root / "day-without-slot.png")
    close_and_wait(app)


@story
def calendar_drag_beyond_the_queue_locks(ctx):
    """(d) A queue card dropped on a free slot after the end of the queue is locked there: it
    takes that slot's date, and its card shows the lock badge and the moved outline."""
    app, palette, colors = drag_fixture(ctx)
    q1, q4 = DRAG["queue-1"], DRAG["queue-4"]
    before = by_name(app)
    img = into_view(app, palette, [q1, q4], "the queue's first and last cards")
    found = thumbs(img, palette)
    badges = muted(img, found[q1])
    beyond = free_below(img, found[q4], "free slot after the queue")
    drag(app, center(found[q1]), center(beyond), colors[q1])
    row = saved(app, before[q1]["uuid"], "queue-1 locked", lambda row: row["scheduleIsManual"])
    check(schedule_of(row) == schedule_of(before[q4]) + WEEKLY, "queue-1 is not on the slot after the queue")
    img = outlined_moves(app, palette, [q1], [], "queue-1 outlined after the queue")
    locked = muted(img, thumbs(img, palette)[q1])
    check(locked >= badges * 3 // 2, f"queue-1 shows no lock badge: {badges} then {locked} muted pixels")
    img.save(ctx.root / "beyond-the-queue.png")
    close_and_wait(app)


@story
def calendar_drag_across_profiles(ctx):
    """(e) A queue card dropped on another profile's free slot joins that profile: it takes
    that slot's date, its unsent DeviantArt tiers and price become the new profile's defaults,
    and the header says so."""
    app, palette, colors = drag_fixture(ctx)
    q2, first = DRAG["queue-2"], DRAG["thursday-first"]
    before = by_name(app)
    img = into_view(app, palette, [q2, first], "queue-2 and Thursday's first card")
    status, found = header_status(img), thumbs(img, palette)
    thursday = free_below(img, found[first], "Thursday free slot")
    drag(app, center(found[q2]), center(thursday), colors[q2])
    row = saved(app, before[q2]["uuid"], "queue-2 on Thursday",
                lambda row: row["scheduleProfile"] == "thursday")
    check(schedule_of(row) == schedule_of(before[first]) + WEEKLY, "queue-2 is not on Thursday's next slot")
    deviantart = da(row)
    check(deviantart["tiers"] == ["Fixture Premium"] and deviantart.get("priceIfNotFree") == 5,
          f"DeviantArt options do not follow thursday: {deviantart}")
    img = outlined_moves(app, palette, [q2], [first], "queue-2 outlined on Thursday")
    check(header_status(img) != status, "the header shows no move summary")
    img.save(ctx.root / "across-profiles.png")
    close_and_wait(app)


@story
def calendar_drag_cancels(ctx):
    """(f) While a card is dragged, its copy follows the pointer and the free places it can
    drop on are highlighted. Escape mid-drag, or a release where nothing accepts the card,
    cancels: publications.json stays byte-identical and no card is outlined."""
    app, palette, colors = drag_fixture(ctx)
    before = app.json_path.read_bytes()
    q1, q4 = DRAG["queue-1"], DRAG["queue-4"]
    img = into_view(app, palette, [q1, q4], "the queue's first and last cards")
    found = thumbs(img, palette)
    spare = free_places(img, area(day_cell(img, found[q4])))
    check(spare, "queue-4's slot shows no free place")
    img = drag(app, center(found[q1]), center(spare[0]), colors[q1], release=False)
    check(free_places(img, board(img), inside=(DROP_FILL, DROP_OVER)), "no free place is highlighted")
    img.save(ctx.root / "mid-drag.png")
    app.key("Escape")
    app.look(lambda img: not follows(img, center(spare[0]), colors[q1])
             and not img.boxes(DROP_FILL, board(img), 20, 20), "Escape to cancel the drag")
    app.x("mouseup", 1)
    stays(lambda: app.json_path.read_bytes() == before, "publications.json after Escape")

    header = (app.shot().w - 150, content(app.last)[1] // 2)  # accepts no card
    drag(app, center(found[q1]), header, colors[q1], onto=False)
    img = app.look(lambda img: not follows(img, header, colors[q1]) and img, "the release to end the drag")
    stays(lambda: app.json_path.read_bytes() == before, "publications.json after a release on the header")
    check(not app.shot().boxes(MOVED, board(app.last), 50, 1), "a cancelled drag outlined a card")
    app.last.save(ctx.root / "cancelled.png")
    close_and_wait(app)
    check(app.json_path.read_bytes() == before, "closing changed publications.json")


QUEUE = [DRAG[n] for n in ("queue-1", "queue-2", "queue-3", "queue-4", "locked")]


def unscheduled_queue_1(app, before):
    """Wait until queue-1 is stored without date, lock and profile; then queue-3 and queue-4
    hold the slots queue-2 and the locked card are in, and both of those are unchanged."""
    q1, q2, q3, q4, locked = QUEUE
    row = saved(app, before[q1]["uuid"], "queue-1 unscheduled", lambda row: "scheduleProfile" not in row)
    kept = {"apparitionTimestampIfDifferentThanSubmission", "scheduleIsManual"} & row.keys()
    check(not kept, f"queue-1 keeps {sorted(kept)}")
    after = by_name(app)
    for name, place in ((q3, q2), (q4, locked)):
        check(schedule_of(after[name]) == schedule_of(before[place]), f"{name} is not where {place} was")
    for name in (q2, locked):
        check(after[name] == before[name], f"{name} changed")


def unscheduled_outlines(app, palette, what):
    """Bring the queue's slots into view; return the capture once queue-1 shows the moved
    outline in the strip and queue-3 and queue-4 on the board, but neither queue-2 nor the
    locked card."""
    q1, q2, q3, q4, locked = QUEUE
    into_view(app, palette, [q2, q3, q4, locked], what)
    return app.look(lambda img: q1 in in_strip(img, palette) and (found := moved(img, palette)) >= {q1, q3, q4}
                    and not found & {q2, locked} and img, what)


@story
def calendar_unschedule_by_drop_on_the_strip(ctx):
    """While a queue card is dragged, the Unscheduled strip is highlighted as a target; dropped
    there, the card loses its date, lock and profile and shows in the strip. The queue cards
    behind it move up a place, the locked card keeps its date, and the cards placed differently
    show the moved outline; the header sums it up."""
    app, palette, colors = drag_fixture(ctx)
    q1 = QUEUE[0]
    before = by_name(app)
    img = into_view(app, palette, QUEUE, "the queue")
    status, found = header_status(img), thumbs(img, palette)
    check(DRAG["unscheduled"] in in_strip(img, palette), "the strip shows no card")
    card = found[DRAG["unscheduled"]]
    target = (card[0] + card[2] + 150, center(card)[1])  # the strip beside its card
    drag(app, center(found[q1]), target, colors[q1], fixed_target=True)
    unscheduled_queue_1(app, before)
    img = unscheduled_outlines(app, palette, "the unscheduled and moved cards outlined")
    check(header_status(img) != status, "the header shows no summary")
    img.save(ctx.root / "strip-drop.png")
    close_and_wait(app)


@story
def calendar_unschedule_by_drop_on_the_empty_zone(ctx):
    """Without an undated publication there is no strip. While a queue card is dragged, an
    empty drop zone at least 48 px tall lies over the months' top, where the strip would be,
    clear of the scrollbar, and nothing on the board or the scrollbar moves; Escape takes it
    away and writes nothing. Dropped on it, highlighted under the pointer, the card is
    unscheduled as on the strip."""
    app = ctx.launch("calendar-drag-dated", size=(1440, 1500))
    palette = Palette.files(app.fixture.glob("art/drag-*.png"))
    navigate(app, "Calendar")
    colors = {name: rgb for rgb, name in palette.name.items()}
    q1 = QUEUE[0]
    before, stored = by_name(app), app.json_path.read_bytes()
    img = into_view(app, palette, QUEUE, "the queue")
    check(strip_height(img) < 30, f"a {strip_height(img)} px strip shows without an undated card")
    top = board(img)[1]
    target = (img.w // 2, top + 24)  # the zone is fixed to the top of the viewport

    def zone(img, fill):
        boxes = img.boxes(fill, (0, top, img.w, top + 48), 300, 44)
        return boxes and boxes[0]

    # Aim at a card far from both edge bands. Measure the board after the pointer has
    # reached that card, not from the earlier wheel-scroll capture.
    found = thumbs(img, palette)
    middle = sum(list_view(img)[0][1::2]) // 2
    held = min(QUEUE, key=lambda name: abs(center(found[name])[1] - middle))
    img, source = aim_drag(app, colors[held])
    found = thumbs(img, palette)
    beside = (center(source)[0] + 40, center(source)[1])
    copy = (beside[0], beside[1], beside[0] + 130, beside[1] + 130)
    kept = {name: box for name, box in found.items() if name in QUEUE and name != held
            and box[1] > top + 60 and not (box[0] < copy[2] and copy[0] < box[0] + box[2]
                                           and box[1] < copy[3] and copy[1] < box[1] + box[3])}
    check(kept, "no other queue card shows below the zone's place, clear of the copy")

    thumb = list_view(img)[1]  # the scrollbar thumb, which the zone leaves whole

    def unmoved(img, what):
        now = {name: thumbs(img, palette).get(name) for name in kept}
        check(now == kept, f"{what}: the queue cards are at {now}, not {kept}")
        check(list_view(img)[1] == thumb, f"{what}: the scrollbar thumb is {list_view(img)[1]}, not {thumb}")

    drag_from_thumb(app, source, beside, colors[held], onto=False, release=False)
    try:
        img = app.look(lambda img: zone(img, DROP_FILL) and img, "the empty drop zone over the months' top")
        unmoved(img, "the drag's start")
        img.save(ctx.root / "zone.png")
        app.key("Escape")
        img = app.look(lambda img: not zone(img, DROP_FILL) and img, "Escape to take the zone away")
        unmoved(img, "the drag's end")
        img.save(ctx.root / "zone-gone.png")
    finally:
        app.x("mouseup", 1)
    stays(lambda: app.json_path.read_bytes() == stored, "publications.json after Escape")

    img = into_view(app, palette, QUEUE, "the queue")
    img = drag(app, center(thumbs(img, palette)[q1]), target, colors[q1], fixed_target=True)
    check(zone(img, DROP_OVER), "the zone is not highlighted under the pointer")
    unscheduled_queue_1(app, before)
    img = unscheduled_outlines(app, palette, "the unscheduled and moved cards outlined")
    img.save(ctx.root / "zone-drop.png")
    close_and_wait(app)


@story
def calendar_unschedule_from_the_panel_with_the_keyboard(ctx):
    """Tab to queue-1, Enter opens its panel and U unschedules it: the store changes as for a
    drop, the panel stays open on the card, now in the strip, and once the focus moves on the
    cards placed differently show the moved outline."""
    app, palette, _ = drag_fixture(ctx)
    q1 = QUEUE[0]
    before = by_name(app)
    into_view(app, palette, QUEUE, "the queue")
    app.park()
    for _ in range(30):
        app.key("Tab")
        try:  # as in the lock story: a first capture can predate the Tab
            app.look(lambda img: outlined(img, palette, q1), "Tab to outline queue-1", 6)
            break
        except Failure:
            pass
    else:
        raise Failure("Tab never outlined queue-1")
    app.key("Return")
    app.look(lambda img: preview_in_panel(img, palette, q1), "Enter to open queue-1's panel")
    app.last.save(ctx.root / "panel-before.png")
    app.key("u")
    unscheduled_queue_1(app, before)
    img = app.look(lambda img: q1 in in_strip(img, palette) and preview_in_panel(img, palette, q1) and img,
                   "queue-1 in the strip with its panel open")
    img.save(ctx.root / "panel.png")
    app.key("Escape")
    app.look(lambda img: not panel(img), "Escape to close the panel")
    app.key("Tab")  # the focus outline would hide queue-1's moved outline
    img = unscheduled_outlines(app, palette, "the unscheduled and moved cards outlined")
    img.save(ctx.root / "keyboard.png")
    close_and_wait(app)


def scrolled_by(img, start):
    """How far, in content pixels, the list has scrolled since its scrollbar thumb was `start`:
    a thumb pixel scrolls viewport/thumb pixels."""
    (_, top, _, bottom), thumb = list_view(img)
    return thumb and (thumb[1] - start[1]) * (bottom - top) / thumb[3]


def hold_at_bottom(app, palette, colors, name):
    """Drag `name`'s card into the list's bottom 40 px band and keep the button down; return the
    scrollbar thumb before the drag and the point held."""
    img = app.shot()
    region, thumb = list_view(img)
    found = thumbs(img, palette)[name]
    edge = (center(found)[0], region[3] - 20)
    drag(app, center(found), edge, colors[name], onto=False, release=False)
    return thumb, edge


@story
def calendar_drag_scrolls_at_the_edge(ctx):
    """(g) Queue-1 held still in the list's bottom band scrolls the list until free places of
    weeks out of view when the drag began come into view; dropped on such a Tuesday place, it
    is locked on that slot and shows the moved outline, and the list stays scrolled. Queue-4
    held at the edge and cancelled with Escape writes nothing and leaves the list where it
    scrolled to."""
    # The board ends a month after the later of queue-4's month and today's (calendar.feature):
    # when queue-4 falls late in a month, a taller list shows nearly all of it from the start
    # and leaves no week below to scroll in.
    app, palette, colors = drag_fixture(ctx, size=(1440, 1100))
    q1, q4 = DRAG["queue-1"], DRAG["queue-4"]
    before = by_name(app)
    img = into_view(app, palette, [q1, q4], "the queue's first and last cards")
    region = list_view(img)[0]
    tuesday = day_cell(img, thumbs(img, palette)[q4])
    # Tuesdays after queue-4's in view, each a week later: those showing 20 px or more. A
    # Tuesday shown less has its free places more than 20 px below the list, where `unseen`
    # counts them as out of view.
    later = [c for c in img.boxes(DAY, region, 40, 20) if abs(c[0] - tuesday[0]) <= 2 and c[1] > tuesday[1]]
    start, edge = hold_at_bottom(app, palette, colors, q1)

    def unseen(img):
        """Whole Tuesday free places, clear of both bands, that were below the list when the
        drag began."""
        (_, top, _, bottom), moved_by = list_view(img)[0], scrolled_by(img, start)
        return moved_by and [p for p in free_places(img, board(img), inside=(DROP_FILL, DROP_OVER))
                             if abs(p[0] - tuesday[0]) <= 8 and p[1] + moved_by > region[3] + 20
                             and top + 60 < center(p)[1] < bottom - 60]
    try:
        app.look(unseen, "a free place of a week out of view to scroll in", 60)
        app.last.save(ctx.root / "held.png")
        # Leaving the band stops the list, so the free place stays where the capture shows it.
        middle = (edge[0], (region[1] + region[3]) // 2)
        app.x("mousemove", "--window", app.wid, *middle)
        img = app.look(lambda img: follows(img, middle, colors[q1]) and img, "the copy off the band")
        spare = unseen(img)
        check(spare, "no free place of a week out of view after the list stopped")
        target = center(spare[0])
        for step in range(1, 5):
            app.x("mousemove", "--window", app.wid, middle[0] + (target[0] - middle[0]) * step // 4,
                  middle[1] + (target[1] - middle[1]) * step // 4)
            time.sleep(0.05)
        app.look(lambda img: follows(img, target, colors[q1]) and over(img, target), "the free place under the pointer")
    finally:
        app.x("mouseup", 1)
    row = saved(app, before[q1]["uuid"], "queue-1 locked", lambda row: row["scheduleIsManual"])
    weeks, rest = divmod(schedule_of(row) - schedule_of(before[q4]), WEEKLY)
    check(rest == 0 and weeks >= 2 and weeks > len(later),
          f"queue-1 is {weeks} weeks (+{rest} s) after queue-4; {len(later)} later Tuesdays were in view")
    img = app.look(lambda img: q1 in moved(img, palette) and img, "queue-1 outlined where it dropped")
    check(scrolled_by(img, start) > 0, "the list jumped back after the drop")
    img.save(ctx.root / "dropped.png")

    # Back up from the list's end, so a held card has room to scroll it.
    into_view(app, palette, [q4], "queue-4's card")
    saved_bytes = app.json_path.read_bytes()
    start, edge = hold_at_bottom(app, palette, colors, q4)
    try:
        app.look(lambda img: scrolled_by(img, start) > 100, "queue-4 held at the edge to scroll the list")
        app.key("Escape")
        app.look(lambda img: not follows(img, edge, colors[q4]), "Escape to cancel the drag")
    finally:
        app.x("mouseup", 1)
    stays(lambda: app.json_path.read_bytes() == saved_bytes, "publications.json after Escape")
    check(scrolled_by(app.shot(), start) > 100, "the list jumped back after the cancelled drag")
    app.last.save(ctx.root / "cancelled.png")
    close_and_wait(app)


def lock_toggle(img, thumb):
    """The lock toggle under `thumb`: the last badge of its card (a badge's inside is the page
    colour), and whether it reads lock, grey, rather than unlocked, tan."""
    x, y, w, h = thumb
    found = [b for b in img.boxes(PAGE, (x, y + h, x + w, y + h + 40), 8, 6) if b[2] < w and b[3] <= 16]
    if not found:
        return None
    box = found[-1]
    pixels = crop(img, (box[0] - 1, box[1] - 1, box[2] + 2, box[3] + 2))
    tan = any(pixels[i] >= pixels[i + 1] >= pixels[i + 2] and pixels[i] - pixels[i + 2] >= 0x18
              for i in range(0, len(pixels), 3))
    return box, not tan


def loading(img, palette=None):
    """Whether a Calendar card in view still shows "Loading preview…": its text, unlike a
    thumbnail, leaves the card's own background 60 px tall or more (as "Artwork unavailable"
    does, which the `calendar-drag` fixture never shows). Given the `palette`, a background
    around a thumbnail, as an unframed card's is, does not count."""
    shown = thumbs(img, palette).values() if palette else ()
    return any(box[3] >= 60 and not any(within(thumb, area(box)) for thumb in shown)
               for color in (CARD, CARD_HOVER) for box in img.boxes(color, board(img), 60, 60))


def reads(app, palette, name, lock, what):
    """Wait until `name`'s lock toggle reads lock (`lock`) or unlocked, every card in view shows
    its thumbnail, and the toggle stays put for three captures in a row. Return its box."""
    shown = []

    def steady(img):
        toggle = not loading(img) and lock_toggle(img, thumbs(img, palette).get(name) or (0, 0, 0, 0))
        shown[:] = [toggle and toggle[1] == lock and toggle[0]] + shown[:2]
        return shown[0] and shown == shown[:1] * 3 and shown[0]
    return app.look(steady, what)


def click_lock_toggle(app, palette, name, locked):
    def target(img, thumb):
        if not loading(img) and (toggle := lock_toggle(img, thumb)) and toggle[1] == locked:
            return center(toggle[0])

    # A wheel step or preview can shift the badge when the pointer leaves the list gutter.
    # Recheck the badge under the pointer before sending the single click.
    aim_at_thumb(app, lambda img: thumbs(img, palette).get(name), f"{name}'s lock toggle", target=target)
    app.x("click", 1)


@story
def calendar_card_lock_toggle_mouse_and_keyboard(ctx):
    """Queue-1's lock toggle reads unlocked: a click locks it at its date without opening the
    panel and it reads lock; another click returns it to its queue. With its panel open, the
    toggle and the panel's schedule Lock agree. Tab to queue-1, then L locks it and L again
    unlocks it; L typed in the panel's Date field changes nothing."""
    app, palette, _ = drag_fixture(ctx)
    q1 = DRAG["queue-1"]
    uuid_, at = by_name(app)[q1]["uuid"], schedule_of(by_name(app)[q1])

    def stored(lock, what):
        row = saved(app, uuid_, what, lambda row: row["scheduleIsManual"] == lock)
        check(schedule_of(row) == at, f"queue-1 moved to {schedule_of(row)} from {at}")

    into_view(app, palette, [q1], "queue-1's card")
    for lock in (True, False):
        click_lock_toggle(app, palette, q1, not lock)
        stored(lock, f"queue-1's lock set to {lock} by its toggle")
        reads(app, palette, q1, lock, f"queue-1's toggle to read {lock}")
        check(not panel(app.last), "the toggle opened the panel")
        app.last.save(ctx.root / f"{'locked' if lock else 'unlocked'}.png")

    _, side, _ = select_card(app, palette, q1)
    for lock in (True, False):
        click_lock_toggle(app, palette, q1, not lock)
        stored(lock, f"queue-1's lock set to {lock} beside the panel")

        def agree(img, lock=lock):
            ticks = publishing_panel_checks(img, side)
            thumb = thumbs(img, palette).get(q1)
            shown = preview_in_panel(img, palette, q1) and thumb and lock_toggle(img, thumb)
            return shown and shown[1] == lock and ticks and ticks[0][1] == lock and img
        app.look(agree, f"the toggle and the panel's Lock to read {lock}").save(
            ctx.root / f"panel-{'locked' if lock else 'unlocked'}.png")
    app.park()
    app.key("Escape")
    app.look(lambda img: not panel(img), "Escape to close the panel")

    for _ in range(30):
        app.key("Tab")
        try:
            # A probe of this capture size takes over 2 s: leave room for a second one, as the
            # first can capture the board before the app applied the Tab and miss queue-1.
            app.look(lambda img: outlined(img, palette, q1), "Tab to outline queue-1", 6)
            break
        except Failure:
            pass
    else:
        raise Failure("Tab never outlined queue-1")
    for lock in (True, False):
        app.key("l")
        stored(lock, f"queue-1's lock set to {lock} by L")
        reads(app, palette, q1, lock, f"queue-1's toggle to read {lock} after L")
        app.last.save(ctx.root / f"key-{'locked' if lock else 'unlocked'}.png")

    img, side, _ = select_card(app, palette, q1)
    digest = app.digest()
    date = date_inputs(img, side)[0]
    app.click((date[0] + 8, date[1] + date[3] // 2))
    app.key("l")
    stays(lambda: preview_in_panel(app.shot(), palette, q1), "the panel while typing L in the Date field")
    check(app.digest() == digest, "L typed in the Date field wrote publications.json")
    close_and_wait(app)


@story
def calendar_panel_lock_and_unlock(ctx):
    """Ticking Lock in an unlocked queue card's panel keeps its date and shows its lock badge;
    clearing it on the locked queue card returns that card to its queue, at the same place, and
    its badge goes. No other card changes."""
    app, palette, _ = drag_fixture(ctx)
    q1, locked = DRAG["queue-1"], DRAG["locked"]
    before = by_name(app)
    for name, lock in ((q1, True), (locked, False)):
        into_view(app, palette, [name], f"{name}'s card")
        img, side, _ = select_card(app, palette, name)
        # Schedule Lock is above the delivery and option checkboxes.
        boxes = publishing_panel_checks(img, side)
        check(boxes and boxes[0][1] != lock, f"{name}'s Lock reads {boxes}")
        badges = muted(img, thumbs(img, palette)[name])
        app.click(center(boxes[0][0]))
        row = saved(app, before[name]["uuid"], f"{name}'s lock set to {lock}",
                    lambda row: row["scheduleIsManual"] == lock)
        check(schedule_of(row) == schedule_of(before[name]), f"{name} moved")
        after = by_name(app)
        for other in (DRAG[n] for n in ("queue-2", "queue-3", "queue-4")):
            check(after[other] == before[other], f"{other} changed")

        def reloaded(img, name=name, lock=lock, side=side, badges=badges):
            shown = thumbs(img, palette).get(name)
            ticks = publishing_panel_checks(img, side)
            count = shown and muted(img, shown)
            badge = count and (count >= badges * 3 // 2 if lock else count * 3 // 2 <= badges)
            return badge and ticks and ticks[0][1] == lock and img
        app.look(reloaded, f"{name}'s Lock and lock badge after the reload").save(
            ctx.root / f"{'lock' if lock else 'unlock'}.png")
    close_and_wait(app)


@story
def calendar_panel_deletes_its_publication(ctx):
    """Delete… ends an unsent card's panel and asks first, over the Calendar: Cancel writes
    nothing; Confirm removes only the entry, keeps its artwork and closes the panel."""
    app, palette, _ = drag_fixture(ctx)
    name = DRAG["unscheduled"]
    row = by_name(app)[name]
    artwork = next(app.fixture.rglob(name))
    before = app.digest()
    app.look(lambda img: name in thumbs(img, palette), "the Unscheduled strip's card")
    for confirm in (False, True):
        img, side, _ = select_card(app, palette, name)
        app.click(center(buttons(img, area(side), 40)[-1]))  # Delete…, the panel's last control
        banner, found = app.look(lambda img: (n := notice(img)) and len(n[1]) == 2 and n,
                                 "the panel's delete confirmation")
        app.last.save(ctx.root / f"confirm-{confirm}.png")
        confirm_button, cancel_button = found
        app.click(center(confirm_button if confirm else cancel_button))
        app.look(lambda img: not notice(img), "the confirmation to close")
        if not confirm:
            stays(lambda: app.digest() == before, "publications.json after Cancel")
    wait_until(lambda: all(r["uuid"] != row["uuid"] for r in app.rows()), f"deletion of {name} to persist")
    check(artwork.exists(), f"deleting the entry removed its artwork {artwork}")
    app.look(lambda img: not panel(img) and name not in thumbs(img, palette) and img,
             "the panel to close and the card to leave the strip").save(ctx.root / "deleted.png")
    close_and_wait(app)


def blank_strip(app, keep):
    """Keeps only the first `keep` of the gallery's blank rows, which are pinned, and takes
    their date off: they show in the Unscheduled strip whatever the day. The other rows go, or
    their dates, decades ahead, would make a board of hundreds of months that every keystroke
    lays out again, slow enough to split a burst of typing into several saves. Refresh then
    shows them. Returns the kept rows."""
    marked = [row for row in app.rows() if needs_generation(row)][:keep]
    kept = {row["uuid"] for row in marked}

    def change(rows):
        rows[:] = [row for row in rows if row["uuid"] in kept]
        for row in rows:
            row.pop("apparitionTimestampIfDifferentThanSubmission")

    app.edit_rows(change)
    press_footer(app, 0)  # Refresh
    return marked


def description_tint(img, thumb, color, base=0x22):
    """Pixels of the first badge (description/AI), excluding the blue frame and other badges.
    Count blends because glyphs and outlines can fall on fractional positions."""
    x, y, _, h = thumb
    data, target = crop(img, (x, y + h, 18, 14)), [c - base for c in color]
    count = 0
    for i in range(0, len(data), 3):
        share = [(data[i + k] - base) / target[k] for k in range(3) if abs(target[k]) >= 30]
        count += bool(share) and min(share) >= 0.4 and max(share) - min(share) <= 0.25
    return count


@story
def calendar_panel_describe_save_failure_retry_and_restart(ctx):
    """An unsent card's panel edits its draft: a burst of typing in Title, with Unicode and
    literal markup, saves once or twice; a multi-line Description persists verbatim and Escape
    leaves it with the panel open; Save draft persists; a failed save keeps the text and Retry
    save lands it; closing saves a dirty title; the text survives a restart. The panel stays on
    its card throughout, and L and l typed in the fields never toggle the focused card's lock."""
    app = ctx.launch("gallery", size=(1100, 1500))
    palette = Palette.manifest(app.fixture / "gallery-fixture-manifest.json")
    target = blank_strip(app, 1)[0]
    name, stored = target["files"][0]["basename"], lambda: app.row(target["uuid"])
    navigate(app, "Calendar")
    strip_card(app, palette, name)
    # With the card focused, an L reaching the board would toggle its lock: typed in a field,
    # none may. Its lock is on and it has no date, so a toggle would change scheduleIsManual.
    app.park()
    app.key("Tab")
    app.look(lambda img: outlined(img, palette, name), f"Tab to outline {name}")
    check(stored()["scheduleIsManual"], f"{name} is not locked")

    def fields():
        """Title, Description, Generate and Save draft, located afresh while the panel shows
        the card: a header status line appearing after a save can move them."""
        img, side, _ = app.look(lambda img: preview_in_panel(img, palette, name), f"{name}'s panel")
        found = panel_fields(img, side)
        check(found, "the unsent panel shows no Title and Description")
        return found

    title, editor, _, save = fields()
    # Debounced title: one burst of keystrokes is one save, with Unicode and literal markup.
    typed = "Édité ✓ 雪 <i>raw</i> & more"
    watch = InodeWatch(app.json_path)
    type_into(app, title, typed)
    wait_until(lambda: stored()["title"] == typed, "debounced title save")
    saves = watch.stop()
    check(1 <= saves <= 2, f"{len(typed)} keystrokes caused {saves} saves")
    # Multiline description: newlines and literal markup persist verbatim.
    lines = ["Line A <b>not bold</b> 雪", "", "Line C — ünïcödé [x](y)"]
    title, editor, _, save = fields()
    type_into(app, editor, None, lines)
    wait_until(lambda: stored()["description"] == "\n".join(lines), "description save")
    app.key("Escape")
    stays(lambda: preview_in_panel(app.shot(), palette, name), "the panel after Escape in Description", 1)
    check(stored()["scheduleIsManual"] and outlined(app.last, palette, name),
          "L typed in Description toggled the lock or moved the card focus")
    app.last.save(ctx.root / "described.png")
    # Explicit save: Save draft persists before the debounce would.
    title, editor, _, save = fields()
    type_into(app, title, "Explicit save")
    app.click(center(save))
    wait_until(lambda: stored()["title"] == "Explicit save", "explicit save", 5)
    # Failure keeps the dirty field; Retry save lands it once the store is writable again.
    digest = app.digest()
    status = header_status(app.shot())
    app.fixture.chmod(0o555)
    try:
        type_into(app, title, "Kept through failure ✓")
        app.look(lambda img: header_status(img) != status, "a save failure message", 20)
        stays(lambda: app.digest() == digest, "publications.json after a failed save", 2)
    finally:
        app.fixture.chmod(0o755)
    fields()
    app.last.save(ctx.root / "failed.png")
    press_footer(app, 1)  # Retry save
    wait_until(lambda: stored()["title"] == "Kept through failure ✓", "retried save")
    app.look(lambda img: header_status(img) == status, "the retried save's status")
    # Closing with an unsaved edit saves it before exiting.
    title, editor, _, save = fields()
    type_into(app, title, "Saved by close")
    close_and_wait(app)
    check(stored()["title"] == "Saved by close", "close lost the dirty title")
    check(stored()["scheduleIsManual"], "L or l typed in a field toggled the card's lock")
    app = ctx.launch("gallery", size=(1100, 1500))
    check(stored()["description"] == "\n".join(lines), "restart lost the description")
    navigate(app, "Calendar")
    img, side, _ = strip_card(app, palette, name)
    check(panel_fields(img, side), "the restarted panel shows no Title and Description")
    img.save(ctx.root / "restarted.png")
    close_and_wait(app)


@story
def calendar_panel_generate_install_consent(ctx):
    """Local Ollama and a model not installed, chosen in the toolbar; Generate in the panel asks
    to install, in the toolbar: Cancel neither pulls nor chats, a model change while it asks is
    ignored, and Confirm pulls then generates with that model. The panel's state line and the
    card's badge then show the result."""
    app = ctx.launch("gallery", settings={"installed_models": ["gemma4:31b"]}, size=(1440, 900))
    palette = Palette.manifest(app.fixture / "gallery-fixture-manifest.json")
    marked = blank_strip(app, 1)[0]
    name = marked["files"][0]["basename"]
    navigate(app, "Calendar")
    openrouter, local, small, large = app.look(lambda img: len(found := toolbar(img)) == 5 and found,
                                               "the toolbar's choices and Generate missing")[:4]
    for choice in (local, small):
        app.click(center(choice))
        app.look(lambda img: pressed(img, choice), "provider/model choice")
    strip_card(app, palette, name)
    # The panel narrows the board, so the toolbar's choices may move: locate them afresh.
    openrouter, local, small, large = toolbar(app.last)[:4]

    def generate():
        img, side, _ = app.look(lambda img: preview_in_panel(img, palette, name), f"{name}'s panel")
        app.click(center(panel_fields(img, side)[2]))  # Generate
        return app.look(notice, "install consent")

    def pulls():
        return [call for call in app.lines("http-calls.jsonl") if call["path"] in ("/api/pull", "/api/chat")]

    _, (confirm, cancel) = generate()
    app.last.save(ctx.root / "consent.png")
    app.click(center(cancel))
    app.look(lambda img: not notice(img), "consent to close")
    stays(lambda: not pulls(), "no pull after refusal")
    # Stale consent: the app refuses a newer model choice while consent is pending, so the
    # consent can only act on the selection it names.
    _, (confirm, cancel) = generate()
    app.click(center(large))
    app.park()
    stays(lambda: pressed(app.shot(), small) and not pressed(app.shot(), large),
          "the model choice while consent is pending", 2)
    stays(lambda: not pulls(), "no pull or generation while consent is pending", 1)
    app.click(center(cancel))
    app.look(lambda img: not notice(img), "consent to close")
    # Fresh consent for the current choice installs that model, then generates.
    _, (confirm, cancel) = generate()
    app.click(center(confirm))
    wait_until(lambda: [c["path"] for c in pulls()] == ["/api/pull", "/api/chat"], "pull then chat")
    check(all(c["model"] == "gemma4:26b-a4b" for c in pulls()), f"wrong model {pulls()}")
    wait_until(lambda: app.row(marked["uuid"])["title"].startswith("Fixture generated"), "generated title")

    def shown(img):
        """Generated (green) in the panel; a done badge (green, the missing one's red gone)."""
        found = preview_in_panel(img, palette, name)
        thumb = in_strip(img, palette).get(name)
        return (found and thumb and img.stems(TODAY, area(found[1]))
                and description_tint(img, thumb, TODAY) >= 8 and description_tint(img, thumb, ERROR) < 8 and img)

    app.park()
    app.look(shown, "the panel's Generated line and the card's done badge").save(ctx.root / "generated.png")
    close_and_wait(app)


@story
def calendar_generate_missing_badges_and_summary(ctx):
    """Generate missing (N) in the toolbar runs the batch: while one record is held, exactly its
    card shows the generating badge and the summary line shows; a second press writes nothing.
    Once released, the store holds the generated records with the failed one still blank, the
    badges show done and failed, and the summary changed again."""
    # The first chat reply fails and the third waits for the release below, so the running
    # state is checked while it cannot move; the long deadline keeps the held record alive.
    settings = {"installed_models": ["gemma4:31b"], "local_failures": 1, "local_hold": 3,
                "ai_timeout_ms": 60000}
    app = ctx.launch("gallery", settings=settings, size=(1440, 900))
    palette = Palette.manifest(app.fixture / "gallery-fixture-manifest.json")
    marked = blank_strip(app, 3)
    names = [row["files"][0]["basename"] for row in marked]
    navigate(app, "Calendar")
    app.look(lambda img: set(names) <= in_strip(img, palette).keys(), "the three blank cards in the strip")
    openrouter, local, small, large = app.look(lambda img: len(found := toolbar(img)) == 5 and found,
                                               "the toolbar's choices and Generate missing")[:4]
    for choice in (local, large):  # the installed model
        app.click(center(choice))
        app.look(lambda img: pressed(img, choice), "provider/model choice")
    app.park()
    generate = toolbar(app.shot())[4]
    y = generate[1] + generate[3] + 2
    summary = (0, y, board(app.last)[2], 24)  # the line under the choices
    # The idle line is the local fit's, once its result replaces the short "Checking…".
    idle = app.look(lambda img: img.stems(INK, (400, y, board(img)[2], y + 24)) and crop(img, summary),
                    "the local fit line")
    app.click(center(generate))
    app.park()
    wait_until(lambda: (app.fixture / "local-chat-held").exists(), "the third chat reply held")
    # The batch runs in its Admitted order, which its chat requests follow: the record held
    # is the marked one not yet requested.
    uuid_of = {row["files"][0]["basename"]: row["uuid"] for row in marked}
    asked = [uuid_of[palette.name[tuple(call["image_rgb"])]]
             for call in app.lines("http-calls.jsonl") if call["path"] == "/api/chat"]
    check(len(asked) == 2, f"chat requests before the hold: {asked}")
    batch = asked + [uuid for uuid in uuid_of.values() if uuid not in asked]
    held = app.row(batch[2])["files"][0]["basename"]

    def one_active(img):
        strip = in_strip(img, palette)
        active = [name for name in names if name in strip and description_tint(img, strip[name], ACCENT) >= 8]
        return active == [held] and img

    running = app.look(one_active, "exactly the held card's generating badge")
    running.save(ctx.root / "running.png")
    check(crop(running, summary) != idle, "no batch summary while running")
    second, third = (app.row(uuid) for uuid in batch[1:])
    check(not needs_generation(second) and needs_generation(third),
          "an earlier record not persisted while the batch runs")
    # A second press while the batch runs is refused on the status line and writes nothing.
    digest, status = app.digest(), header_status(running)
    app.click(center(toolbar(running)[4]))
    app.park()
    app.look(lambda img: header_status(img) != status, "the second press's refusal")
    stays(lambda: app.digest() == digest, "publications.json after a second press", 2)
    (app.fixture / "local-chat-release").write_text("release")
    wait_until(lambda: not needs_generation(app.row(batch[2])), "the last record")

    def settled(img):
        """No generating badge; done badges on the generated cards and a failed one on the
        failed card, once the last reload lands."""
        strip = in_strip(img, palette)
        if not set(names) <= strip.keys():
            return None
        by_uuid = {uuid_of[name]: strip[name] for name in names}
        return (not any(description_tint(img, box, ACCENT) >= 8 for box in by_uuid.values())
                and all(description_tint(img, by_uuid[uuid], TODAY) >= 8 for uuid in batch[1:])
                and description_tint(img, by_uuid[batch[0]], ERROR) >= 8 and img)

    finished = app.look(settled, "done and failed badges and no card generating")
    finished.save(ctx.root / "finished.png")
    check(crop(finished, summary) != crop(running, summary), "the summary did not change")
    failed = app.row(batch[0])
    check(needs_generation(failed), f"failed record {failed}")
    # A generated image stays editable, its panel's state line reading Generated (green).
    done = app.row(batch[1])["files"][0]["basename"]
    strip_card(app, palette, done)
    app.look(lambda img: (found := preview_in_panel(img, palette, done)) and panel_fields(img, found[1])
             and img.stems(TODAY, area(found[1])), "the generated image's editable panel reading Generated")
    close_and_wait(app)


@story
def prompt_search_exact_and_missing_archive(ctx):
    app = ctx.launch("prompt-search", size=(1100, 1150))  # all three cards on screen
    palette = Palette.files(app.fixture.glob("pick/*.png"))
    search(app)
    img, region, blocks = previews(app, palette, "Pick")
    check(len(blocks) == 3, f"prompt-search listed {len(blocks)}")
    app.look(lambda img: img.boxes(PROMPT_EXACT, content(img), 40, 20), "an exact prompt label")
    # Pick prompt text starts collapsed under its heading; Show opens it, Hide closes it again.
    text_lines = lambda img: img.boxes(PROMPT_TEXT, content(img), 40, 20)
    check(not text_lines(app.last), "Pick prompt text open by default")
    for state in ("open", "close"):
        toggle = app.look(lambda img: buttons(img, area(img.boxes(PROMPT_EXACT, content(img), 40, 20)[0]))[:1],
                          "the prompt Show/Hide button")[0]
        app.click(center(toggle))
        app.look(lambda img: bool(text_lines(img)) == (state == "open"), f"the Pick prompt text to {state}")
    query = app.look(lambda img: inputs(img, (0, 0, 400, img.h))[:1], "prompt query input")[0]
    type_into(app, query, "MOONLIT EXACT PROMPT — <literal> 雪")
    search(app)
    exact = [n for n in palette.name.values() if n.startswith("prompt.txt_") and "ffff" not in n]
    app.look(lambda img: [n for n, _ in palette.blocks(img, content(img))] == exact, "only the exact match")
    close_and_wait(app)
    app = ctx.launch("prompt-search-missing-archive", fixture="missing")
    palette = Palette.files(app.fixture.glob("pick/*.png"))
    search(app)
    img, _, blocks = previews(app, palette, "Pick")
    # A missing archive disables prompt lookup (docs/features/config.feature): no prompt inputs.
    check([n for n, _ in blocks] == ["plain.png"], f"missing archive listed {blocks}")
    check(not inputs(img, (0, 0, 400, img.h)), "prompt search offered without an archive")
    close_and_wait(app)


@story
def reopen_keeps_saved_edits(ctx):
    app = ctx.launch("mixed", size=(1100, 1500))  # the whole panel, date inputs included
    palette = Palette.files(app.fixture.glob("art/*.png"))
    row = next(r for r in app.rows() if not is_delivered(r) and not r["apparitions"])
    uuid_, target = row["uuid"], row["files"][0]["basename"]

    def undate(rows):  # platformless and undated, it shows in the Unscheduled strip
        next(r for r in rows if r["uuid"] == uuid_).pop("apparitionTimestampIfDifferentThanSubmission")

    app.edit_rows(undate)
    press_footer(app, 0)  # Refresh
    navigate(app, "Calendar")
    img, side, _ = strip_card(app, palette, target)
    type_into(app, panel_fields(img, side)[0], "Reopened ✓")  # Title
    wait_until(lambda: app.row(uuid_)["title"] == "Reopened ✓", "saved edit")
    close_and_wait(app)
    app = ctx.launch("reopen")
    check(app.row(uuid_)["title"] == "Reopened ✓", "reopen reinitialised the fixture")
    close_and_wait(app)


SIZES = ((700, 900), (1100, 760), (1500, 1000))


def viewer_image(img, palette, name):
    """The black viewer, with no workflow UI visible, fits the selected original."""
    # Scrollable descriptions have a scrollbar in the rightmost 10 pixels.
    bars = [img.px(x, y) for x in (2, img.w // 2, img.w - 15) for y in (2, img.h - 3)]
    shown = [b for n, b in palette.blocks(img, (0, 0, img.w, img.h)) if n == name]
    return (all(px == (0, 0, 0) for px in bars) and not img.boxes(HEADER, None, 20, 20)
            and not img.boxes(CARD, None, 20, 20) and shown and shown[0])


def wheel_down(app, count=1):
    app.x("mousemove", "--window", app.wid, 30, app.last.h // 2,
          "click", "--repeat", count, "--delay", 60, 5)


def read_viewer_description(app, palette, box, name, root):
    app.click(center(box))
    app.look(lambda img: viewer_image(img, palette, name), "long description's original image first")
    check(not app.last.stems(INK, (0, 0, app.last.w, app.last.h)), "text is visible before scrolling")
    app.last.save(root / "viewer-image-first.png")
    wheel_down(app)
    app.look(lambda img: img.stems(INK, (0, img.h - 60, img.w, img.h)),
             "description heading and first lines after one wheel step")
    app.last.save(root / "viewer-first-scroll.png")
    wheel_down(app, 30)
    app.look(lambda img: not palette.blocks(img, (0, 0, img.w, img.h))
             and img.stems(INK, (0, img.h - 70, img.w, img.h)), "description end visible")
    app.last.save(root / "viewer-description-end.png")


def read_viewer_with_keyboard(app, palette, box, name, root):
    def image_first(img):
        return (viewer_image(img, palette, name)
                and not img.stems(INK, (0, 0, img.w, img.h)))

    def text_at_bottom(img):
        return img.stems(INK, (0, img.h - 75, img.w, img.h))

    app.click(center(box))
    app.look(image_first, "viewer reopened at the image")
    app.key("Down")
    app.look(text_at_bottom, "Down reveals the description")
    app.last.save(root / "viewer-keyboard-down.png")
    app.key("Up")
    app.look(image_first, "Up returns to the image")
    app.key("Next")  # X11 Page Down
    app.look(text_at_bottom, "Page Down reaches the description")
    app.key("Prior")  # X11 Page Up
    app.look(image_first, "Page Up returns to the image")
    app.key("space")
    app.look(text_at_bottom, "Space reaches the description")
    app.key("End")
    app.look(lambda img: text_at_bottom(img) and any(
        y + h >= img.h - 1 for _, y, _, h in img.boxes(THUMB, (img.w - 12, 0, img.w, img.h), 6, 10)),
        "End reaches the bottom of the description")
    app.last.save(root / "viewer-keyboard-end.png")
    app.key("Home")
    app.look(image_first, "Home returns to the image")
    app.key("Escape")


def seed_viewer_rows(rows):
    """The first two rows, gallery rows waiting for metadata: the first gets a description
    taller than the viewer, the second has none."""
    rows[0]["description"] = "\n".join(
        f"{i:02}. Far across the water, the lights of the city are beginning to glow."
        for i in range(1, 41)) + "\nThe copper lantern is still burning."
    rows[1]["description"] = ""


@story
def thumbnail_opens_the_viewer_and_closing_keeps_the_view(ctx):
    """Pick keeps its tab and scroll position when the viewer closes; the Calendar
    panel's preview shows the publication's description below its image, and closing the
    viewer keeps the panel open."""
    app = ctx.launch("gallery")
    palette = Palette.manifest(app.fixture / "gallery-fixture-manifest.json")
    app.edit_rows(seed_viewer_rows)
    close_and_wait(app)
    app = ctx.launch("gallery")
    search(app)

    def view(img):
        region, thumb = list_view(img)
        return tabs(img), (region, thumb), palette.blocks(img, region)

    for tab, close in (("Pick", "click"), ("Pick", "Escape")):
        navigate(app, tab)
        jump(app, 0.45)
        _, _, blocks = previews(app, palette, tab)
        if not blocks:  # a Pick stop can fall between two rows of thumbnails
            scroll_by(app, -40)
            previews(app, palette, f"{tab} - 40 px")
        app.park()
        before = view(app.shot())
        name, box = before[2][0]
        app.click(center(box))
        # The 480x300 original, not its thumbnail, centred and never upscaled.
        x, y, w, h = app.look(lambda img: viewer_image(img, palette, name), f"{tab} viewer with {name}")
        check((w, h) == (480, 300) and abs(x + w // 2 - app.last.w // 2) <= 2,
              f"{tab} viewer shows {name} at {(x, y, w, h)}")
        image_first = app.last.data
        wheel_down(app, 3)
        if tab == "Pick":
            stays(lambda: app.shot().data == image_first, "Pick artwork viewer remains image-only", 1)
        if close == "click":
            app.click((10, 10))
        else:
            app.key("Escape")
        app.park()
        app.look(lambda img: view(img) == before, f"{tab} to keep its tab and scroll after {close}")

    # Only the two seeded rows stay, undated: they show in the Unscheduled strip whatever the
    # day, and the board is a few weeks long.
    seeded = app.rows()[:2]
    name, blank = (row["files"][0]["basename"] for row in seeded)

    def strip_seeded(rows):
        rows[:] = rows[:2]
        for row in rows:
            row.pop("apparitionTimestampIfDifferentThanSubmission")

    app.edit_rows(strip_seeded)
    press_footer(app, 0)  # Refresh
    # Keep the description taller than one viewport so the end needs another keypress.
    app.resize(1100, 930)
    navigate(app, "Calendar")
    app.look(lambda img: {name, blank} <= in_strip(img, palette).keys(), "the seeded cards in the strip")
    digest = app.digest()
    _, _, preview = strip_card(app, palette, name)
    read_viewer_description(app, palette, preview, name, ctx.root)
    app.key("Escape")
    _, _, preview = app.look(lambda img: preview_in_panel(img, palette, name), "the panel restored")
    read_viewer_with_keyboard(app, palette, preview, name, ctx.root)
    app.look(lambda img: preview_in_panel(img, palette, name), "the panel kept after keyboard reading")
    _, _, preview = strip_card(app, palette, blank)
    app.click(center(preview))
    app.look(lambda img: viewer_image(img, palette, blank), "publication without a description")
    image_first = app.last.data
    wheel_down(app, 3)
    app.key("End", "Next", "space")
    stays(lambda: app.shot().data == image_first, "blank publication viewer remains image-only", 1)
    app.last.save(ctx.root / "viewer-image-only.png")
    app.key("Escape")
    app.look(lambda img: tabs(img)[TABS.index("Calendar")][1] and preview_in_panel(img, palette, blank),
             "the Calendar and its panel restored from image-only")
    check(app.digest() == digest, "opening and reading changed saved metadata")
    close_and_wait(app)


@story
def every_visible_card_loads_its_own_image(ctx):
    """At narrow/default/wide sizes, jumps and resizes leave no visible card without its
    own image (pixel identity against the gallery manifest), and no Pick card's text crosses
    into its neighbour."""
    app = ctx.launch("gallery", size=SIZES[0])
    palette = Palette.manifest(app.fixture / "gallery-fixture-manifest.json")
    search(app, limit_index=2)
    for size in SIZES:
        app.resize(*size)
        for tab in ("Pick",):
            navigate(app, tab)
            for fraction in (1.0, 0.45, 0.0, 0.8):
                what = f"{tab} at {size} {fraction:.0%}"
                jump(app, fraction)
                img, region, blocks = previews(app, palette, what)
                if not blocks:
                    # Pick cards are about as tall as the view, so a stop can fall between two
                    # rows of thumbnails; 40 px up, the upper row's always shows.
                    scroll_by(app, -40)
                    img, region, blocks = previews(app, palette, f"{what} - 40 px")
                check(blocks, f"{what} shows no artwork")
                # Long digest names wrap inside their card instead of running across.
                spilled = [box for box in gutters(img, region) if not clear(img, box, PAGE)]
                check(not spilled, f"Pick card text crosses the gutters {spilled} at {size}")
    close_and_wait(app)


# Runner -------------------------------------------------------------------------------------
def build(repo):
    tool("cargo", "build", "--locked", "--release", "--example", "ui_acceptance", "--features",
         "desktop", cwd=repo, timeout=3600)
    target = Path(os.environ.get("CARGO_TARGET_DIR", repo / "target"))
    return target / "release" / "examples" / "ui_acceptance"


def alarm(signum, frame):
    raise Failure(f"story exceeded its {STORY_BUDGET}s budget")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--keep", action="store_true", help="keep artifacts after success")
    parser.add_argument("stories", nargs="*", help="story names (default: all)")
    args = parser.parse_args()
    selected = [s for s in STORIES if not args.stories or s.__name__ in args.stories]
    check(selected, f"unknown stories {args.stories}; known: {[s.__name__ for s in STORIES]}")
    repo = Path(__file__).resolve().parent.parent
    binary = (args.binary or build(repo)).resolve()
    root = Path(tempfile.mkdtemp(prefix="publicator-native-replay.", dir="/tmp"))
    print(f"artifacts: {root}", flush=True)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    signal.signal(signal.SIGALRM, alarm)
    failures = []
    display = Display(root)
    try:
        display.start()
        for function in selected:
            ctx = Context(display, binary, root / function.__name__)
            started = time.monotonic()
            error = None
            signal.alarm(STORY_BUDGET)
            try:
                function(ctx)
            except Exception as caught:
                error = caught
                ctx.evidence()
            finally:
                signal.alarm(0)
                try:
                    ctx.close()
                except Failure as cleanup:
                    error = error or cleanup
            status = "PASS" if error is None else "FAIL"
            print(f"{status} {function.__name__} ({time.monotonic() - started:.0f}s)", flush=True)
            if error is not None:
                failures.append(function.__name__)
                traceback.print_exception(error, limit=-3)
    finally:
        display.close()
        remaining = leaked(root)
        if remaining:
            failures.append("cleanup")
            print(f"FAIL cleanup: {remaining}")
    print(f"{len(selected) - len([f for f in failures if f != 'cleanup'])} passed, "
          f"{len(failures)} failed")
    if failures or args.keep:
        print(f"artifacts kept: {root}")
    else:
        shutil.rmtree(root, ignore_errors=True)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
