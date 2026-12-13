#!/usr/bin/env python3
"""End-to-end checks for jk, driven through a real pseudo terminal.

Every case starts the compiled binary, types keys at it, and inspects both the
rendered screen and what the program wrote to stdout after leaving the
alternate screen (that tail is the hand-over contract with the shell).

Usage:
    python3 scripts/smoke.py [/path/to/jk]
"""

import fcntl
import os
import pty
import re
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
COLUMNS, ROWS = 120, 30

# Quitting takes two presses of the same key.
QUIT = ["q", "q"]

# A throw-away HOME for every child process, so the machine's real
# ~/.config/jk.toml never leaks into the results.
SCRATCH_HOME = None

# CSI, OSC and two-byte escape sequences.
ANSI = re.compile(
    r"\x1b\[[0-9;?]*[ -/]*[@-~]"  # CSI
    r"|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)"  # OSC
    r"|\x1b[@-Z\\-_]"  # two byte escapes
)

LEAVE_ALT_SCREEN = b"\x1b[?1049l"
SHOW_CURSOR = b"\x1b[?25h"

FAILURES = []


def strip_ansi(text):
    return ANSI.sub("", text)


def check(name, condition, detail=""):
    if condition:
        print(f"  PASS  {name}")
    else:
        FAILURES.append(name)
        print(f"  FAIL  {name}" + (f"  ({detail})" if detail else ""))


class Capture:
    """Everything the child wrote to the terminal, plus the useful projections."""

    def __init__(self):
        self.chunks = []

    def feed(self, data):
        self.chunks.append(data)

    @property
    def raw(self):
        return b"".join(self.chunks)

    def text(self):
        return strip_ansi(self.raw.decode("utf-8", "replace"))

    def handover(self):
        """What was printed after the last exit from the alternate screen."""
        index = self.raw.rfind(LEAVE_ALT_SCREEN)
        if index == -1:
            return ""
        tail = self.raw[index + len(LEAVE_ALT_SCREEN) :]
        # The pty translates a bare newline into CRLF once raw mode is off.
        return strip_ansi(tail.decode("utf-8", "replace")).replace("\r\n", "\n")


class Screen:
    """Replays what the child wrote into a character grid.

    The capture is a stream of diffs, so a word is not necessarily contiguous in
    it; replaying the escapes gives the screen as the user sees it.
    """

    def __init__(self, rows=ROWS, columns=COLUMNS):
        self.rows = rows
        self.columns = columns
        self.reset()

    def reset(self):
        self.grid = [[" "] * self.columns for _ in range(self.rows)]
        self.row = 0
        self.column = 0

    def feed(self, data):
        text = data.decode("utf-8", "replace")
        index = 0
        while index < len(text):
            char = text[index]
            if char == "\x1b":
                if index + 1 < len(text) and text[index + 1] == "[":
                    end = index + 2
                    while end < len(text) and not ("@" <= text[end] <= "~"):
                        end += 1
                    if end >= len(text):
                        return
                    self.csi(text[index + 2 : end], text[end])
                    index = end + 1
                    continue
                if index + 1 < len(text) and text[index + 1] == "]":
                    end = text.find("\x07", index)
                    index = len(text) if end < 0 else end + 1
                    continue
                index += 2
                continue
            if char == "\r":
                self.column = 0
            elif char == "\n":
                self.row += 1
                if self.row >= self.rows:
                    self.grid.pop(0)
                    self.grid.append([" "] * self.columns)
                    self.row = self.rows - 1
            elif char == "\b":
                self.column = max(0, self.column - 1)
            else:
                if 0 <= self.row < self.rows and 0 <= self.column < self.columns:
                    self.grid[self.row][self.column] = char
                self.column += 1
            index += 1

    def csi(self, params, final):
        if params.startswith("?"):
            return
        body = "".join(char for char in params if char.isdigit() or char == ";")
        numbers = [(int(part) if part else 0) for part in body.split(";")] if body else []

        def value(position=0, default=1):
            number = numbers[position] if len(numbers) > position else default
            return number if number else default

        if final == "A":
            self.row = max(0, self.row - value())
        elif final == "B":
            self.row = min(self.rows - 1, self.row + value())
        elif final == "C":
            self.column = min(self.columns - 1, self.column + value())
        elif final == "D":
            self.column = max(0, self.column - value())
        elif final == "G":
            self.column = max(0, min(self.columns - 1, value() - 1))
        elif final == "H":
            self.row = max(0, min(self.rows - 1, value(0) - 1))
            self.column = max(0, min(self.columns - 1, value(1) - 1))
        elif final == "J":
            mode = numbers[0] if numbers else 0
            if mode == 2:
                self.reset()
            else:
                for column in range(self.column, self.columns):
                    self.grid[self.row][column] = " "
                for row in range(self.row + 1, self.rows):
                    self.grid[row] = [" "] * self.columns
        elif final == "K":
            for column in range(self.column, self.columns):
                self.grid[self.row][column] = " "

    def lines(self):
        return ["".join(row).rstrip() for row in self.grid]

    def text(self):
        return "\n".join(self.lines())


class Session:
    """A running jk process on its own pty, for step-by-step interaction."""

    def __init__(self, binary, args=(), cwd=None, env=None, settle=0.5, argv=None, piped_stdout=False):
        master, slave = pty.openpty()
        fcntl.ioctl(master, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLUMNS, 0, 0))

        environment = {k: v for k, v in os.environ.items() if k not in ("VISUAL", "EDITOR")}
        environment["TERM"] = "xterm-256color"
        environment["HOME"] = SCRATCH_HOME
        if env:
            environment.update(env)

        self.master = master
        self.capture = Capture()
        self.piped = bytearray()
        self._pipe_read = None

        def become_session_leader():
            # Give the child its own controlling terminal, so `/dev/tty` works
            # even when its stdout is redirected (that is the whole point of
            # the piped_stdout case).
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

        if piped_stdout:
            read_fd, write_fd = os.pipe()
            stdout_target = write_fd
        else:
            read_fd = None
            stdout_target = slave

        command = argv if argv is not None else [binary, *args]
        self.proc = subprocess.Popen(
            command,
            stdin=slave,
            stdout=stdout_target,
            stderr=slave,
            cwd=cwd,
            env=environment,
            preexec_fn=become_session_leader,
            close_fds=True,
        )
        os.close(slave)
        if piped_stdout:
            os.close(write_fd)
            self._pipe_read = read_fd
        self.drain(settle)

    def _read(self, fd):
        try:
            return os.read(fd, 1 << 16)
        except OSError:
            return b""

    def drain(self, seconds):
        deadline = time.time() + seconds
        while time.time() < deadline:
            watched = [self.master]
            if self._pipe_read is not None:
                watched.append(self._pipe_read)
            ready, _, _ = select.select(watched, [], [], 0.05)
            for fd in ready:
                data = self._read(fd)
                if not data:
                    if fd == self._pipe_read:
                        os.close(self._pipe_read)
                        self._pipe_read = None
                    continue
                if fd == self.master:
                    self.capture.feed(data)
                else:
                    self.piped += data

    def send(self, keys, wait=0.12):
        for key in keys:
            try:
                os.write(self.master, key.encode())
            except OSError:
                return
            self.drain(wait)

    def alive(self):
        return self.proc.poll() is None

    def stays_alive(self, seconds=0.5):
        """Drains for a while, then reports whether the process is still running."""
        self.drain(seconds)
        return self.alive()

    def exits(self, timeout=3.0):
        """Waits for the process to finish; True when it did."""
        deadline = time.time() + timeout
        while self.proc.poll() is None and time.time() < deadline:
            self.drain(0.05)
        return self.proc.poll() is not None

    def text(self):
        return self.capture.text()

    def screen(self):
        """Everything drawn so far, replayed into a grid."""
        screen = Screen()
        screen.feed(self.capture.raw)
        return screen

    def wait_exit(self, timeout=10.0):
        deadline = time.time() + timeout
        while self.proc.poll() is None and time.time() < deadline:
            self.drain(0.05)
        timed_out = self.proc.poll() is None
        if timed_out:
            self.proc.kill()
        self.drain(0.15)
        self.proc.wait()
        if timed_out:
            raise SystemExit(f"jk did not exit within {timeout}s")
        return self.proc.returncode

    def close(self):
        if self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait()
        self.drain(0.05)
        if self._pipe_read is not None:
            os.close(self._pipe_read)
            self._pipe_read = None
        try:
            os.close(self.master)
        except OSError:
            pass


def run(binary, keys, args=(), cwd=None, env=None, timeout=10.0):
    """Starts jk on a pty, types `keys`, and returns (exit code, capture)."""
    session = Session(binary, args=args, cwd=cwd, env=env)
    try:
        session.send(keys)
        code = session.wait_exit(timeout)
        return code, session.capture
    finally:
        session.close()


def make_fixture(root, hidden=False):
    os.makedirs(os.path.join(root, "alpha"))
    os.makedirs(os.path.join(root, "beta"))
    with open(os.path.join(root, "alpha", "inner.txt"), "w") as handle:
        handle.write("inner content\n")
    with open(os.path.join(root, "note.txt"), "w") as handle:
        handle.write("alpha\nbeta\ngamma\n")
    with open(os.path.join(root, "blob.bin"), "wb") as handle:
        handle.write(b"\x00\x01\x02\x03binary payload")
    if hidden:
        with open(os.path.join(root, ".hidden"), "w") as handle:
            handle.write("secret\n")


def write_config(home, text):
    path = os.path.join(home, ".config", "jk.toml")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as handle:
        handle.write(text)
    return path


def main():
    global SCRATCH_HOME
    binary = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target", "release", "jk")
    if not os.path.isfile(binary):
        raise SystemExit(f"binary not found: {binary}\nrun `cargo build --release` first")

    print(f"testing {binary}")
    with tempfile.TemporaryDirectory(prefix="jk-smoke-") as tmp:
        SCRATCH_HOME = os.path.join(tmp, "home")
        os.makedirs(SCRATCH_HOME)
        fixture = os.path.join(tmp, "fixture")
        os.makedirs(fixture)
        make_fixture(fixture)
        hidden_fixture = os.path.join(tmp, "hiddenfixture")
        os.makedirs(hidden_fixture)
        make_fixture(hidden_fixture, hidden=True)

        alpha = os.path.realpath(os.path.join(fixture, "alpha"))
        note = os.path.realpath(os.path.join(fixture, "note.txt"))
        blob = os.path.realpath(os.path.join(fixture, "blob.bin"))

        print("\n# browsing")
        code, capture = run(binary, QUIT, cwd=fixture)
        screen = capture.text()
        check("exits with status 0 on q q", code == 0, f"exit={code}")
        check("prints nothing on quit", capture.handover() == "", repr(capture.handover()))
        check("restores the cursor", capture.raw.rstrip().endswith(SHOW_CURSOR))
        check("middle column counts entries", "4 items" in screen, "fixture has no dotfiles")
        check("lists the entries", "alpha/" in screen and "note.txt" in screen)
        check("previews the directory under the cursor", "inner.txt" in screen)
        check("shows key hints", "j/k move" in screen and "O bookmark" in screen)

        print("\n# quit confirmation")
        session = Session(binary, cwd=fixture)
        try:
            session.send(["q"])
            check("a single q does not quit", session.stays_alive())
            check(
                "a single q asks for confirmation",
                "press q again to quit" in session.text(),
                session.text()[-200:],
            )
            session.send(["j"])
            session.send(["q"])
            check("another key disarms the prompt", session.stays_alive())
            session.send(["q"])
            check("two fresh presses quit", session.exits())
        finally:
            session.close()

        session = Session(binary, cwd=fixture)
        try:
            session.send(["q"])
            session.send(["\x1b"])
            check("a different quit key does not confirm", session.stays_alive())
            session.send(["q"])
            check("the earlier q was disarmed by Esc", session.stays_alive())
            session.send(["q"])
            check("the matching second press quits", session.exits())
        finally:
            session.close()

        session = Session(binary, cwd=fixture)
        try:
            session.send(["\x03"])
            check("a single ctrl-c does not quit", session.stays_alive())
            session.send(["\x03"])
            check("a second ctrl-c quits", session.exits())
        finally:
            session.close()

        print("\n# hidden files")
        code, capture = run(binary, QUIT, cwd=hidden_fixture)
        screen = capture.text()
        check("dotfiles are shown by default", ".hidden" in screen)
        check("the listing includes them", "5 items" in screen)

        hidden_home = os.path.join(tmp, "hiddenhome")
        os.makedirs(hidden_home)
        write_config(hidden_home, "show_hidden = false\n")
        code, capture = run(binary, QUIT, cwd=hidden_fixture, env={"HOME": hidden_home})
        screen = capture.text()
        check("show_hidden = false hides dotfiles", ".hidden" not in screen)
        check("and changes the entry count", "4 items" in screen)

        code, capture = run(binary, [".", *QUIT], cwd=hidden_fixture, env={"HOME": hidden_home})
        check("dot shows them again for this run", ".hidden" in capture.text())

        with open(os.path.join(hidden_home, ".config", "jk.toml")) as handle:
            check("dot never rewrites the config", handle.read() == "show_hidden = false\n")

        print("\n# entering directories")
        code, capture = run(binary, ["\r"], cwd=fixture)
        check("enter on a directory hands over its path", capture.handover() == alpha + "\n", repr(capture.handover()))
        check("exits with status 0", code == 0)

        code, capture = run(binary, ["l", "h", "\r"], cwd=fixture)
        check("l then h returns to the directory we left", capture.handover() == alpha + "\n", repr(capture.handover()))

        code, capture = run(binary, ["l", *QUIT], cwd=fixture)
        check("l browses into the child directory", "inner.txt" in capture.text())
        check("quit after l prints nothing", capture.handover() == "")

        print("\n# path prompt")
        jump_root = os.path.join(tmp, "jump")
        one_dir = os.path.join(jump_root, "one")
        os.makedirs(one_dir)
        os.makedirs(os.path.join(jump_root, "two"))
        one_dir = os.path.realpath(one_dir)
        with open(os.path.join(one_dir, "a.txt"), "w") as handle:
            handle.write("hello\n")
        with open(os.path.join(one_dir, "z.bin"), "wb") as handle:
            handle.write(b"\x00\x01")
        z_path = os.path.join(one_dir, "z.bin")
        a_path = os.path.join(one_dir, "a.txt")

        # `: <absolute dir>` jumps there; its last entry proves where we landed.
        code, capture = run(binary, [":", one_dir, "\r", "G", "\r"], cwd=jump_root)
        check("`:<dir>` jumps to that directory", capture.handover() == z_path + "\n", repr(capture.handover()))

        # `: <file>` lands in the file's directory with the file selected.
        jump_editor = os.path.join(tmp, "jump-editor.sh")
        with open(jump_editor, "w") as handle:
            handle.write("#!/bin/sh\nexit 0\n")
        os.chmod(jump_editor, 0o755)
        # Enter on a text file now hands the process to the editor, so verify the
        # jump by moving onto the next entry (z.bin) and handing that one over.
        code, capture = run(binary, [":", a_path, "\r", "j", "\r"], cwd=jump_root)
        check("`:<file>` jumps to its directory", capture.handover() == z_path + "\n", repr(capture.handover()))

        # A relative path is resolved against the current directory.
        code, capture = run(binary, [":", "one", "\r", "G", "\r"], cwd=jump_root)
        check(
            "a relative path resolves against the current directory",
            capture.handover() == z_path + "\n",
            repr(capture.handover()),
        )

        # Tab completes `<tmp>/jump/o` into `<tmp>/jump/one/`.
        code, capture = run(binary, [":", os.path.join(jump_root, "o"), "\t", "\r", "G", "\r"], cwd=jump_root)
        check("Tab completes the typed path", capture.handover() == z_path + "\n", repr(capture.handover()))

        # A bad path is reported in the prompt and Esc closes it.
        code, capture = run(binary, [":", "no-such-place", "\r", "\x1b", *QUIT], cwd=jump_root)
        check("a bad path is reported in the prompt", "no such path" in capture.text())
        check("the prompt can be cancelled", code == 0, f"exit={code}")

        print("\n# clean stdout")
        session = Session(binary, cwd=fixture, piped_stdout=True)
        try:
            session.send(["\r"])  # Enter on alpha/
            session.wait_exit()
            check(
                "the hand-over path is the only thing on stdout",
                bytes(session.piped) == alpha.encode() + b"\n",
                repr(bytes(session.piped)[:120]),
            )
            check(
                "the interface itself is drawn on the terminal",
                b"\x1b[?1049h" in session.capture.raw,
            )
        finally:
            session.close()

        print("\n# jk shell-init")
        result = subprocess.run([binary, "shell-init"], capture_output=True, text=True)
        check(
            "shell-init prints a shell function",
            "jk()" in result.stdout and "cd --" in result.stdout,
            result.stdout[:120],
        )
        check("shell-init exits 0", result.returncode == 0, result.stderr)
        check("shell-init passes subcommands through", "install|uninstall" in result.stdout)
        check("the wrapper hands jk a cwd file", "JK_CWD_FILE" in result.stdout)

        wrap_bin = os.path.join(tmp, "wrapbin")
        os.makedirs(wrap_bin)
        os.symlink(binary, os.path.join(wrap_bin, "jk"))
        wrapper = 'eval "$(jk shell-init)"; jk; printf "PWD=%s\\n" "$PWD"'
        session = Session(
            binary,
            argv=["bash", "-c", wrapper],
            cwd=fixture,
            env={"PATH": wrap_bin + ":/usr/bin:/bin"},
            settle=1.0,
        )
        try:
            session.send(["\r"])  # Enter on alpha/: the wrapper cds there
            session.wait_exit()
            text_after = session.text()
            check(
                "the shell-init wrapper changes the shell directory",
                "PWD=" + alpha in text_after,
                text_after[-200:],
            )
        finally:
            session.close()

        print("\n# cwd file")
        cwd_home = os.path.join(tmp, "cwdhome")
        os.makedirs(cwd_home)
        cwd_target = os.path.join(tmp, "cwd-out.txt")
        cwd_editor = os.path.join(tmp, "cwd-editor.sh")
        with open(cwd_editor, "w") as handle:
            handle.write("#!/bin/sh\nexit 0\n")
        os.chmod(cwd_editor, 0o755)

        def cwd_run(keys, env_extra=None, config_text=None, args_extra=()):
            cfg = os.path.join(cwd_home, ".config", "jk.toml")
            if config_text is not None:
                write_config(cwd_home, config_text)
            elif os.path.exists(cfg):
                os.remove(cfg)
            env = {"HOME": cwd_home, "EDITOR": cwd_editor}
            if env_extra:
                env.update(env_extra)
            return run(binary, keys, args=list(args_extra), cwd=fixture, env=env, timeout=8)

        def cwd_reset():
            if os.path.exists(cwd_target):
                os.remove(cwd_target)

        cwd_reset()
        cwd_run(["\r"], {"JK_CWD_FILE": cwd_target})  # Enter on alpha/
        check(
            "a directory exit writes the cwd file",
            os.path.isfile(cwd_target)
            and open(cwd_target, encoding="utf-8").read() == alpha,
            repr(open(cwd_target, "rb").read()[:80]) if os.path.exists(cwd_target) else "missing",
        )

        cwd_reset()
        cwd_run(["G", "\r"], {"JK_CWD_FILE": cwd_target})  # Enter on note.txt
        check("a file exit writes nothing", not os.path.exists(cwd_target))

        cwd_reset()
        cwd_run(QUIT, {"JK_CWD_FILE": cwd_target})
        check("quitting writes nothing", not os.path.exists(cwd_target))

        cwd_reset()
        cwd_run(["\r"], {"JK_CWD_FILE": cwd_target}, config_text="write_cwd_file = false\n")
        check("write_cwd_file = false disables the hand-off", not os.path.exists(cwd_target))

        cwd_reset()
        cwd_run(
            ["\r"],
            config_text="write_cwd_file = false\n",
            args_extra=(f"--cwd-file={cwd_target}",),
        )
        check(
            "--cwd-file still writes when the feature is off",
            os.path.isfile(cwd_target),
            "the explicit flag wins",
        )

        print("\n# sh-clean")
        clean_home = os.path.join(tmp, "cleanhome")
        os.makedirs(clean_home)
        bashrc = os.path.join(clean_home, ".bashrc")
        original = (
            "# mine\nexport A=1\n"
            "# >>> jk shell-init >>>\njk() { :; }\n# <<< jk shell-init <<<\n"
            'eval "$(jk shell-init)"\nexport B=2\n'
        )
        with open(bashrc, "w") as handle:
            handle.write(original)

        result = subprocess.run(
            [binary, "--sh-clean"], capture_output=True, text=True,
            env={"HOME": clean_home, "PATH": "/usr/bin:/bin"},
        )
        check("--sh-clean exits 0", result.returncode == 0, result.stderr)
        with open(bashrc) as handle:
            cleaned = handle.read()
        check(
            "--sh-clean removes the block and the bare eval line",
            cleaned == "# mine\nexport A=1\nexport B=2\n",
            repr(cleaned),
        )
        backups = [name for name in os.listdir(clean_home) if name.startswith(".bashrc.jk-bak-")]
        check("--sh-clean keeps a backup", len(backups) == 1, backups)
        if backups:
            with open(os.path.join(clean_home, backups[0])) as handle:
                check("the backup holds the original profile", handle.read() == original)

        result = subprocess.run(
            [binary, "shell-clean"], capture_output=True, text=True,
            env={"HOME": clean_home, "PATH": "/usr/bin:/bin"},
        )
        check(
            "shell-clean is an alias for --sh-clean",
            result.returncode == 0 and "nothing to clean" in result.stdout,
            result.stdout,
        )

        result = subprocess.run(
            [binary, "--sh-clean", "/tmp"], capture_output=True, text=True,
            env={"HOME": clean_home, "PATH": "/usr/bin:/bin"},
        )
        check("--sh-clean refuses other arguments", result.returncode != 0, result.stdout)

        print("\n# sh-install")
        inst_home = os.path.join(tmp, "insthome")
        os.makedirs(inst_home)
        inst_bashrc = os.path.join(inst_home, ".bashrc")
        with open(inst_bashrc, "w") as handle:
            handle.write("# mine\nexport A=1\n")
        install_env = {"HOME": inst_home, "PATH": "/usr/bin:/bin"}

        result = subprocess.run(
            [binary, "--sh-install"], capture_output=True, text=True, env=install_env
        )
        check("--sh-install exits 0", result.returncode == 0, result.stderr)
        with open(inst_bashrc) as handle:
            installed_profile = handle.read()
        check(
            "--sh-install adds the marked wrapper block",
            "# >>> jk shell-init >>>" in installed_profile
            and 'eval "$(jk shell-init)"' in installed_profile
            and "# <<< jk shell-init <<<" in installed_profile,
            repr(installed_profile),
        )
        check(
            "--sh-install keeps the existing content",
            installed_profile.startswith("# mine\nexport A=1\n"),
            repr(installed_profile),
        )
        check(
            "--sh-install explains how to enable it",
            'eval "$(jk shell-init)"' in result.stdout,
            result.stdout,
        )
        check(
            "--sh-install backs the profile up",
            any(name.startswith(".bashrc.jk-bak-") for name in os.listdir(inst_home)),
            os.listdir(inst_home),
        )

        result = subprocess.run(
            [binary, "--sh-install"], capture_output=True, text=True, env=install_env
        )
        check(
            "--sh-install is idempotent",
            "already has jk's wrapper" in result.stdout,
            result.stdout,
        )

        result = subprocess.run(
            [binary, "--sh-clean"], capture_output=True, text=True, env=install_env
        )
        with open(inst_bashrc) as handle:
            check("--sh-clean undoes --sh-install", handle.read() == "# mine\nexport A=1\n")

        print("\n# automatic shell install")
        auto_home = os.path.join(tmp, "autohome")
        os.makedirs(auto_home)
        auto_bashrc = os.path.join(auto_home, ".bashrc")
        with open(auto_bashrc, "w") as handle:
            handle.write("# mine\nexport A=1\n")

        code, capture = run(binary, QUIT, cwd=fixture, env={"HOME": auto_home})
        with open(auto_bashrc) as handle:
            auto_profile = handle.read()
        check(
            "the first run installs the shell wrapper",
            "# >>> jk shell-init >>>" in auto_profile,
            repr(auto_profile),
        )
        check(
            "the first run says what it did",
            "installed the shell wrapper" in capture.text(),
            capture.text()[-300:],
        )
        check(
            "the first run explains how to enable it",
            'eval "$(jk shell-init)"' in capture.text(),
            capture.text()[-300:],
        )
        check(
            "the existing profile content survives",
            auto_profile.startswith("# mine\nexport A=1\n"),
            repr(auto_profile),
        )

        code, capture = run(binary, QUIT, cwd=fixture, env={"HOME": auto_home})
        with open(auto_bashrc) as handle:
            again = handle.read()
        check("the second run does not duplicate it", again == auto_profile, repr(again))

        # A brand new profile: this run installs the wrapper, and because this
        # shell has not loaded it, the directory exit explains what to do.
        hint_home = os.path.join(tmp, "hint_home")
        os.makedirs(hint_home)
        code, capture = run(binary, ["\r"], cwd=fixture, env={"HOME": hint_home})
        check(
            "an unloaded wrapper is reported at exit",
            "not loaded in this shell" in capture.text(),
            capture.text()[-300:],
        )

        # Same fresh situation, but the wrapper drives this run: no reminder.
        hint_home2 = os.path.join(tmp, "hint_home2")
        os.makedirs(hint_home2)
        code, capture = run(
            binary,
            ["\r"],
            cwd=fixture,
            env={"HOME": hint_home2, "JK_CWD_FILE": os.path.join(tmp, "hint-cwd.txt")},
        )
        check(
            "no reminder when the wrapper is active",
            "not loaded in this shell" not in capture.text(),
        )

        off_home = os.path.join(tmp, "autohome-off")
        os.makedirs(off_home)
        write_config(off_home, "write_cwd_file = false\n")
        code, capture = run(binary, QUIT, cwd=fixture, env={"HOME": off_home})
        check(
            "write_cwd_file = false stops the auto install",
            not os.path.exists(os.path.join(off_home, ".bashrc")),
            os.listdir(off_home),
        )

        print("\n# non-text files")
        code, capture = run(binary, ["j", "j", "\r"], cwd=fixture)
        check("enter on a binary file hands over its path", capture.handover() == blob + "\n", repr(capture.handover()))

        print("\n# text files")
        editor = os.path.join(tmp, "fake-editor.sh")
        marker = os.path.join(tmp, "editor-args.txt")
        with open(editor, "w") as handle:
            handle.write('#!/bin/sh\nprintf "%s" "$1" > "' + marker + '"\nexit 7\n')
        os.chmod(editor, 0o755)

        code, capture = run(binary, ["G", "\r"], cwd=fixture, env={"EDITOR": editor})
        check("enter on a text file runs the editor", os.path.isfile(marker))
        if os.path.isfile(marker):
            with open(marker) as handle:
                check("editor receives the file", handle.read() == note, "see marker file")
        check(
            "the editor replaces jk, so no path is printed",
            capture.handover() == "",
            repr(capture.handover()),
        )
        check("jk's exit code becomes the editor's", code == 7, f"exit={code}")

        print("\n# navigation keys")
        code, capture = run(binary, ["\x04", "\x04", "\x15", "\x1b[6~", "\x1b[5~", *QUIT], cwd=fixture)
        check("ctrl-d/ctrl-u and paging keep running", code == 0)
        check("paging does not print anything", capture.handover() == "")

        print("\n# configuration file")
        cfg_home = os.path.join(tmp, "cfghome")
        os.makedirs(os.path.join(cfg_home, ".config"))
        cfg_path = os.path.join(cfg_home, ".config", "jk.toml")
        cfg_editor = os.path.join(tmp, "config-editor.sh")
        cfg_marker = os.path.join(tmp, "config-editor-args.txt")
        with open(cfg_editor, "w") as handle:
            handle.write('#!/bin/sh\nprintf "%s" "$1" > "' + cfg_marker + '"\n')
        os.chmod(cfg_editor, 0o755)

        write_config(cfg_home, 'editor = "' + cfg_editor + '"\n')
        code, capture = run(
            binary, ["G", "\r"], cwd=fixture, env={"HOME": cfg_home, "EDITOR": "/bin/false"}
        )
        check("configured editor beats $EDITOR", os.path.isfile(cfg_marker))
        if os.path.isfile(cfg_marker):
            with open(cfg_marker) as handle:
                check("configured editor receives the file", handle.read() == note)
        check(
            "the configured editor replaces jk too",
            capture.handover() == "",
            repr(capture.handover()),
        )

        write_config(cfg_home, "text_preview = false\n")
        # A directory holding only a text file, so the very first frame already
        # has that file selected.
        only = os.path.join(tmp, "only")
        os.makedirs(only)
        with open(os.path.join(only, "note.txt"), "w") as handle:
            handle.write("alpha\nbeta\ngamma\n")
        code, capture = run(binary, QUIT, cwd=only, env={"HOME": cfg_home})
        screen = capture.text()
        check("text preview can be turned off", "preview disabled" in screen)
        check("no file content when preview is off", "gamma" not in screen)
        check("the browser still runs", code == 0, f"exit={code}")

        write_config(cfg_home, "[columns]\nleft = 50\nmiddle = 10\nright = 40\n")
        code, capture = run(binary, QUIT, cwd=fixture, env={"HOME": cfg_home})
        check("a [columns] block adding up to 100 is accepted", code == 0, f"exit={code}")

        write_config(cfg_home, "[columns]\nleft = 10\nmiddle = 10\nright = 10\n")
        code, capture = run(binary, QUIT, cwd=fixture, env={"HOME": cfg_home})
        check("a column sum other than 100 is reported", "add up to 100" in capture.text())
        check("and the defaults are still used", code == 0, f"exit={code}")

        write_config(cfg_home, "editor = [\n")
        code, capture = run(binary, QUIT, cwd=fixture, env={"HOME": cfg_home})
        check("a broken config still starts", code == 0, f"exit={code}")
        check("a broken config is reported", "jk.toml" in capture.text())

        os.remove(cfg_path)
        code, capture = run(binary, QUIT, cwd=fixture, env={"HOME": cfg_home})
        check("a missing config file means defaults", code == 0 and capture.handover() == "")

        print("\n# jk config")
        cc_home = os.path.join(tmp, "cchome")
        os.makedirs(cc_home)
        cc_marker = os.path.join(tmp, "cc-editor-args.txt")
        cc_editor = os.path.join(tmp, "cc-editor.sh")
        with open(cc_editor, "w") as handle:
            handle.write('#!/bin/sh\nprintf "%s" "$1" > "' + cc_marker + '"\n')
        os.chmod(cc_editor, 0o755)
        cc_path = os.path.join(cc_home, ".config", "jk.toml")
        cc_env = {**os.environ, "HOME": cc_home, "EDITOR": cc_editor, "PATH": "/usr/bin:/bin"}

        result = subprocess.run([binary, "config"], capture_output=True, text=True, env=cc_env)
        check("jk config exits 0", result.returncode == 0, result.stderr)
        check("jk config creates the file", os.path.isfile(cc_path))
        check("jk config reports the creation", "created" in result.stdout, result.stdout)
        if os.path.isfile(cc_path):
            with open(cc_path) as handle:
                created = handle.read()
            check("the default config mentions show_hidden", "show_hidden = true" in created)
            check("the default config mentions bookmarks", "bookmarks = []" in created)
            check("the default config documents columns", "left = 25" in created)
        check("jk config opens the editor", os.path.isfile(cc_marker))
        if os.path.isfile(cc_marker):
            with open(cc_marker) as handle:
                check("jk config edits the right file", handle.read() == cc_path)

        with open(cc_path, "w") as handle:
            handle.write("show_hidden = false\n")
        os.remove(cc_marker)
        result = subprocess.run([binary, "config"], capture_output=True, text=True, env=cc_env)
        check("jk config keeps an existing file", result.returncode == 0)
        with open(cc_path) as handle:
            check("an existing config is not overwritten", handle.read() == "show_hidden = false\n")
        check("an existing config is still opened", os.path.isfile(cc_marker))

        print("\n# special files and the filesystem root")
        fifo_dir = os.path.join(tmp, "fifodir")
        os.makedirs(fifo_dir)
        with open(os.path.join(fifo_dir, "note.txt"), "w") as handle:
            handle.write("hello\n")
        made_fifo = subprocess.run(
            ["mkfifo", os.path.join(fifo_dir, "pipe.fifo")], capture_output=True
        )
        if made_fifo.returncode == 0:
            # Listing a FIFO used to block forever on open(); this must stay responsive.
            try:
                code, capture = run(binary, ["G", "j", "k", *QUIT], cwd=fifo_dir, timeout=6)
                check("a FIFO does not freeze the browser", code == 0, f"exit={code}")
            except SystemExit as error:
                check("a FIFO does not freeze the browser", False, str(error))
        else:
            print("  SKIP  mkfifo is not available")

        try:
            code, capture = run(binary, ["j", "j", "h", "l", *QUIT], args=["/"], cwd=fixture, timeout=8)
            check("the filesystem root stays responsive", code == 0, f"exit={code}")
        except SystemExit as error:
            check("the filesystem root stays responsive", False, str(error))

        print("\n# bookmarks")
        bm_home = os.path.join(tmp, "bmhome")
        os.makedirs(os.path.join(bm_home, ".config"))
        bm_cfg = os.path.join(bm_home, ".config", "jk.toml")
        bm_root = os.path.join(tmp, "bm")
        os.makedirs(os.path.join(bm_root, "alpha"))
        os.makedirs(os.path.join(bm_root, "beta"))
        with open(os.path.join(bm_root, "alpha", "inner.txt"), "w") as handle:
            handle.write("inner\n")
        with open(os.path.join(bm_root, "beta", "marker.txt"), "w") as handle:
            handle.write("beta\n")
        alpha_dir = os.path.realpath(os.path.join(bm_root, "alpha"))
        beta_dir = os.path.realpath(os.path.join(bm_root, "beta"))

        code, capture = run(binary, ["O", *QUIT], cwd=alpha_dir, env={"HOME": bm_home})
        check("O saves the current directory", code == 0, f"exit={code}")
        saved = ""
        if os.path.isfile(bm_cfg):
            with open(bm_cfg) as handle:
                saved = handle.read()
        check("the bookmark is written to the config", alpha_dir in saved, repr(saved))

        code, capture = run(
            binary, ["o", "j", "\r", *QUIT], cwd=beta_dir, env={"HOME": bm_home}, timeout=8
        )
        screen = capture.text()
        check("o lists the bookmarks", "bookmarks" in screen)
        check("Enter jumps into the bookmarked directory", "inner.txt" in screen)

        # A second `o` leaves jk in the current directory.
        code, capture = run(binary, ["o", "o"], cwd=beta_dir, env={"HOME": bm_home})
        check(
            "a second o exits into the current directory",
            capture.handover() == beta_dir + "\n",
            repr(capture.handover()),
        )

        # The same works when the list has no bookmarks at all.
        empty_home = os.path.join(tmp, "emptybm")
        os.makedirs(empty_home)
        # A cwd file is set so this fresh home does not also print the install hint.
        code, capture = run(
            binary,
            ["o", "o"],
            cwd=beta_dir,
            env={"HOME": empty_home, "JK_CWD_FILE": os.path.join(tmp, "emptybm-cwd.txt")},
        )
        check(
            "the current directory is offered even without bookmarks",
            capture.handover() == beta_dir + "\n",
            repr(capture.handover()),
        )

        # A second bookmark, then delete it from the list with d + D.
        code, capture = run(binary, ["O", *QUIT], cwd=beta_dir, env={"HOME": bm_home})
        code, capture = run(
            binary,
            # o opens the list, j moves, d asks for confirmation, the first q
            # cancels it, the second closes the list and the last two quit.
            ["o", "j", "d", "q", "q", *QUIT],
            cwd=bm_root,
            env={"HOME": bm_home},
            timeout=8,
        )
        check("d asks for confirmation before deleting", "press D" in capture.text())
        code, capture = run(
            binary,
            ["o", "j", "j", "d", "D", "q", *QUIT],
            cwd=bm_root,
            env={"HOME": bm_home},
            timeout=8,
        )
        check("the delete confirmation exits cleanly", code == 0, f"exit={code}")
        with open(bm_cfg) as handle:
            saved = handle.read()
        check("D removes the bookmark from the config", beta_dir not in saved, repr(saved))
        check("the other bookmark survives", alpha_dir in saved, repr(saved))

        print("\n# openers")
        op_home = os.path.join(tmp, "ophome")
        os.makedirs(os.path.join(op_home, ".config"))
        op_marker = os.path.join(tmp, "opener-args.txt")
        op_script = os.path.join(tmp, "opener.sh")
        with open(op_script, "w") as handle:
            handle.write('#!/bin/sh\nprintf "%s" "$1" > "' + op_marker + '"\n')
        os.chmod(op_script, 0o755)
        write_config(op_home, '[openers]\ntxt = "' + op_script + '"\n')

        code, capture = run(
            binary, ["G", "\r"], cwd=fixture, env={"HOME": op_home, "EDITOR": "/bin/false"}
        )
        check("an [openers] entry runs instead of the editor", os.path.isfile(op_marker))
        if os.path.isfile(op_marker):
            with open(op_marker) as handle:
                check("the opener receives the file", handle.read() == note)
        check(
            "the opener replaces jk as well",
            capture.handover() == "",
            repr(capture.handover()),
        )

        print("\n# install / uninstall")
        in_home = os.path.join(tmp, "installhome")
        os.makedirs(in_home)
        profile = os.path.join(in_home, ".bashrc")
        with open(profile, "w") as handle:
            handle.write("export FOO=1\n")

        bin_dir = os.path.join(tmp, "localbin")
        installed = os.path.join(bin_dir, "jk")
        plain_env = {
            **os.environ,
            "HOME": in_home,
            "PATH": "/usr/bin:/bin",
            "EDITOR": "/bin/false",
        }

        # Not on PATH, stdin is a pipe: no question, just the profile hint.
        result = subprocess.run(
            [binary, "install", bin_dir], capture_output=True, text=True, env=plain_env
        )
        check("install exits 0", result.returncode == 0, result.stderr)
        check("install copies the binary", os.path.isfile(installed))
        check("the copy is executable", os.access(installed, os.X_OK))
        check("install reports where it went", installed in result.stdout, result.stdout)
        check("install mentions hash -r", "hash -r" in result.stdout, result.stdout)
        check(
            "install suggests the PATH line",
            'export PATH="' + bin_dir + ':$PATH"' in result.stdout,
            result.stdout,
        )
        check(
            "install explains how to enable cd",
            'eval "$(jk shell-init)"' in result.stdout,
            result.stdout,
        )

        # A symlinked directory must be reported as given, and counts as being on
        # PATH when either name is listed (e.g. /usr/sbin -> /usr/bin).
        real_dir = os.path.join(tmp, "realbin")
        os.makedirs(real_dir)
        link_dir = os.path.join(tmp, "linkbin")
        if not os.path.lexists(link_dir):
            os.symlink(real_dir, link_dir)
        result = subprocess.run(
            [binary, "install", link_dir],
            capture_output=True,
            text=True,
            env={**plain_env, "PATH": link_dir + ":/usr/bin:/bin"},
        )
        check(
            "install reports the directory it was given, not the resolved one",
            link_dir + "/jk" in result.stdout,
            result.stdout,
        )
        check(
            "a symlinked directory on PATH needs no PATH advice",
            "is not in $PATH" not in result.stdout,
            result.stdout,
        )
        check("the symlinked install is real", os.path.isfile(os.path.join(real_dir, "jk")))

        result = subprocess.run(
            [binary, "install", link_dir],
            capture_output=True,
            text=True,
            env={**plain_env, "PATH": real_dir + ":/usr/bin:/bin"},
        )
        check(
            "the other name of the same directory also counts as PATH",
            "is not in $PATH" not in result.stdout,
            result.stdout,
        )
        os.remove(os.path.join(real_dir, "jk"))

        result = subprocess.run([installed, "--version"], capture_output=True, text=True)
        check("the installed binary runs", result.returncode == 0 and result.stdout.startswith("jk "))

        result = subprocess.run(
            [binary, "install", bin_dir], capture_output=True, text=True, env=plain_env
        )
        check(
            "installing again overwrites",
            result.returncode == 0 and "updated" in result.stdout,
            result.stdout,
        )

        with open(profile) as handle:
            check("install does not touch the shell profile", handle.read() == "export FOO=1\n")

        # Same directory, but now first on PATH: no question at all.
        on_path_env = {**plain_env, "PATH": bin_dir + ":/usr/bin:/bin"}
        result = subprocess.run(
            [binary, "install", bin_dir], capture_output=True, text=True, env=on_path_env
        )
        check("a directory on PATH installs quietly", result.returncode == 0)
        check(
            "no PATH advice when it is already on PATH",
            "export PATH=" not in result.stdout,
            result.stdout,
        )

        # With a terminal, answering "y" is accepted and explained.
        prompt_session = Session(binary, args=["install", bin_dir], env={"PATH": "/usr/bin:/bin"})
        try:
            prompt_session.drain(0.4)
            prompt_session.send(["y\n"], wait=0.4)
            code = prompt_session.wait_exit()
            output = prompt_session.capture.text()
            check("install asks when the directory is not on PATH", "[y/N]" in output, output)
            check("answering y is acknowledged", "cannot change the shell" in output, output)
            check("the install still finished", code == 0)
        finally:
            prompt_session.close()

        result = subprocess.run(
            [binary, "uninstall"], capture_output=True, text=True, env=on_path_env
        )
        check("uninstall exits 0", result.returncode == 0, result.stderr)
        check("uninstall removes the binary found in PATH", not os.path.exists(installed), result.stdout)
        check("uninstall names the file it removed", installed in result.stdout, result.stdout)
        check("uninstall mentions hash -r", "hash -r" in result.stdout, result.stdout)

        result = subprocess.run(
            [binary, "uninstall"], capture_output=True, text=True, env=on_path_env
        )
        check(
            "uninstalling twice says not installed",
            result.returncode == 0 and "not installed" in result.stdout,
            result.stdout,
        )

        # A different program called jk must not be deleted.
        fake_dir = os.path.join(tmp, "fakedir")
        os.makedirs(fake_dir)
        fake = os.path.join(fake_dir, "jk")
        with open(fake, "w") as handle:
            handle.write("#!/bin/sh\necho other 1.0\n")
        os.chmod(fake, 0o755)
        result = subprocess.run(
            [binary, "uninstall"],
            capture_output=True,
            text=True,
            env={**plain_env, "PATH": fake_dir + ":/usr/bin:/bin"},
        )
        check("uninstall refuses a foreign jk", result.returncode != 0, result.stdout)
        check("and keeps the file", os.path.exists(fake), result.stdout)

        with open(profile) as handle:
            check("the shell profile is untouched throughout", handle.read() == "export FOO=1\n")

        # uninstall also drops jk's wrapper lines from the profile.
        with open(profile, "w") as handle:
            handle.write('export FOO=1\neval "$(jk shell-init)"\n')
        subprocess.run([binary, "install", bin_dir], capture_output=True, text=True, env=on_path_env)
        result = subprocess.run(
            [binary, "uninstall"], capture_output=True, text=True, env=on_path_env
        )
        with open(profile) as handle:
            cleaned_profile = handle.read()
        check(
            "uninstall also cleans the shell profile",
            "jk shell-init" not in cleaned_profile,
            repr(cleaned_profile),
        )
        check(
            "uninstall keeps a profile backup",
            any(name.startswith(".bashrc.jk-bak-") for name in os.listdir(in_home)),
            os.listdir(in_home),
        )

        print("\n# install.sh (no rust needed)")
        dist_binary = os.path.join(ROOT, "dist", "jk")
        install_script = os.path.join(ROOT, "install.sh")
        if os.path.isfile(dist_binary) and os.path.isfile(install_script):
            script_target = os.path.join(tmp, "scriptbin")
            result = subprocess.run(
                [install_script, script_target],
                capture_output=True,
                text=True,
                env={"PATH": "/usr/bin:/bin", "HOME": tmp},
            )
            check("install.sh exits 0", result.returncode == 0, result.stderr)
            check(
                "install.sh installs the static binary",
                os.path.isfile(os.path.join(script_target, "jk")),
            )
            check(
                "install.sh mentions the shell wrapper",
                'eval "$(jk shell-init)"' in result.stdout,
                result.stdout,
            )
            installed_script = subprocess.run(
                [os.path.join(script_target, "jk"), "--version"], capture_output=True, text=True
            )
            check(
                "the script-installed binary runs",
                installed_script.returncode == 0 and installed_script.stdout.startswith("jk "),
            )
        else:
            print("  SKIP  install.sh or dist/jk is missing (run scripts/build-static.sh)")

        print("\n# substring search")
        session = Session(binary, cwd=fixture)
        try:
            check(
                "the first entry starts highlighted",
                "alpha · dir" in session.screen().text(),
            )
            session.send(["/"])
            session.send(["bet"])
            check("the search line shows the typed text", "/bet" in session.screen().text())
            session.send(["\r"])
            screen = session.screen().text()
            check("Enter keeps the match", "beta · dir" in screen, screen[-200:])
            check("and the key hints come back", "j/k move" in screen, screen[-200:])
            session.send([*QUIT])
            check("the browser is still usable afterwards", session.exits())
        finally:
            session.close()

        session = Session(binary, cwd=fixture)
        try:
            session.send(["/"])
            session.send(["bet"])
            session.send(["\x1b"])
            screen = session.screen().text()
            check(
                "Esc returns to where the search started",
                "alpha · dir" in screen,
                screen[-200:],
            )
            check("and the match is not kept", "beta · dir" not in screen, screen[-200:])
            session.send([*QUIT])
            check("quits after a search", session.exits())
        finally:
            session.close()

        session = Session(binary, cwd=fixture)
        try:
            session.send(["/"])
            session.send(["zzz"])
            screen = session.screen().text()
            check(
                "a miss is explained next to the input",
                "/zzz  no match" in screen,
                screen[-200:],
            )
            session.send(["\r"])
            screen = session.screen().text()
            check(
                "Enter on a miss closes quietly",
                "no match" not in screen and "j/k move" in screen,
                screen[-200:],
            )
            session.send([*QUIT])
            check("quits after a miss", session.exits())
        finally:
            session.close()

        # The search reads the listing from the top, wherever the cursor was.
        session = Session(binary, cwd=fixture)
        try:
            session.send(["G"])  # last entry
            session.send(["/"])
            session.send(["alp"])
            session.send(["\r"])
            screen = session.screen().text()
            check("the search always starts at the first entry", "alpha · dir" in screen, screen[-200:])
            session.send([*QUIT])
            check("quits after a search from the bottom", session.exits())
        finally:
            session.close()

        # A hit below the first entry is still reached: "/blob" jumps to the
        # binary, and the second Enter hands its path over like any Enter does.
        code, capture = run(binary, ["/", "b", "l", "o", "b", "\r", "\r"], cwd=fixture)
        check(
            "a match further down the listing is reached",
            capture.handover() == blob + "\n",
            repr(capture.handover()),
        )

        print("\n# lazy file classification")
        lazy = os.path.join(tmp, "lazy")
        os.makedirs(lazy)
        with open(os.path.join(lazy, "a-no-extension"), "w") as handle:
            handle.write("plain text\n")
        with open(os.path.join(lazy, "b-blob"), "wb") as handle:
            handle.write(b"\x00\x01")
        session = Session(binary, cwd=lazy)
        try:
            screen = session.screen().text()
            check(
                "an extensionless text file is still previewed",
                "plain text" in screen,
                screen[-300:],
            )
            session.send(["j"], wait=0.4)
            screen = session.screen().text()
            check("a binary file says so", "binary file" in screen, screen[-200:])
            session.send([*QUIT])
            check("quits after browsing", session.exits())
        finally:
            session.close()

        print("\n# file management")
        manage = os.path.join(tmp, "manage")
        os.makedirs(os.path.join(manage, "sub"))
        with open(os.path.join(manage, "sub", "inner.txt"), "w") as handle:
            handle.write("inner\n")
        for name in ("one.txt", "two.txt", "three.txt"):
            with open(os.path.join(manage, name), "w") as handle:
                handle.write(name + "\n")

        session = Session(binary, cwd=manage)
        try:
            session.send(["v"])
            check("v starts a selection", "SELECT 1 item" in session.screen().text())
            session.send(["j"])
            session.send(["j"])
            screen = session.screen().text()
            check("j grows the selection", "SELECT 3 items" in screen, screen[-200:])
            session.send(["v"])
            screen = session.screen().text()
            check(
                "a second v switches to single-row mode",
                "v toggle" in screen and "SELECT 3 items" in screen,
                screen[-200:],
            )
            session.send(["V"])
            screen = session.screen().text()
            check(
                "V goes back to range mode",
                "j/k extend" in screen and "SELECT 3 items" in screen,
                screen[-200:],
            )
            session.send(["d"])
            screen = session.screen().text()
            check("d asks for confirmation", "press d again to confirm" in screen, screen[-200:])
            session.send(["d"])
            session.drain(0.4)
            screen = session.screen().text()
            check("the delete removes the entries", "one.txt" not in screen, screen[-300:])
            check("the status reports it", "deleted 3 items" in screen, screen[-300:])
            check(
                "the files are gone from disk",
                not os.path.exists(os.path.join(manage, "one.txt")),
                os.listdir(manage),
            )
            session.send(["p"])
            screen = session.screen().text()
            check("p offers both buffers", "paste: d deleted (3)" in screen, screen[-200:])
            session.send(["d"])
            session.drain(0.4)
            screen = session.screen().text()
            check(
                "pd puts the entries back",
                os.path.exists(os.path.join(manage, "one.txt")),
                os.listdir(manage),
            )
            check("the listing shows them again", "one.txt" in screen, screen[-300:])
            session.send([*QUIT])
            check("quits after the delete and paste", session.exits())
        finally:
            session.close()

        session = Session(binary, cwd=manage)
        try:
            session.send(["G"])
            session.send(["v"])
            session.send(["c"])
            session.send(["c"])
            session.drain(0.4)
            screen = session.screen().text()
            check("c reports the copy", "copied 1 item" in screen, screen[-200:])
            session.send(["p"])
            screen = session.screen().text()
            check("p offers the copy buffer", "c copied (1)" in screen, screen[-200:])
            session.send(["c"])
            session.drain(0.4)
            check(
                "a colliding copy gets a .1 suffix",
                os.path.exists(os.path.join(manage, "two.txt.1")),
                os.listdir(manage),
            )
            check("the status reports the paste", "pasted 1 item" in session.screen().text())
            session.send([*QUIT])
            check("quits after the copy and paste", session.exits())
        finally:
            session.close()

        session = Session(binary, cwd=manage)
        try:
            session.send(["v"])
            session.send(["j"])
            session.send(["q"])
            check("q only leaves selection mode", session.stays_alive())
            screen = session.screen().text()
            check("the normal hints come back", "j/k move" in screen, screen[-200:])
            session.send([*QUIT])
            check("then the usual double q quits", session.exits())
        finally:
            session.close()

        session = Session(binary, cwd=manage)
        try:
            session.send(["v"])
            session.send(["d"])
            session.send(["d"])
            session.drain(0.4)
            check(
                "the delete is real from now on",
                not os.path.exists(os.path.join(manage, "sub")),
                os.listdir(manage),
            )
            session.send([*QUIT])
            check("quits with a full delete buffer", session.exits())
        finally:
            session.close()

        cache = os.path.join(SCRATCH_HOME, ".cache", "jk")
        leftovers = (
            [name for name in os.listdir(cache) if name.startswith("trash-")]
            if os.path.isdir(cache)
            else []
        )
        check("the trash is removed when jk exits", leftovers == [], leftovers)

        session = Session(binary, cwd=manage)
        try:
            session.send(["p"])
            screen = session.screen().text()
            check("buffers do not survive a restart", "nothing to paste" in screen, screen[-200:])
            check(
                "and the deleted entry stays deleted",
                not os.path.exists(os.path.join(manage, "sub")),
                os.listdir(manage),
            )
            session.send([*QUIT])
            check("quits after the empty paste", session.exits())
        finally:
            session.close()

        print("\n# fuzzy search (f + fzf)")
        fuzzy_home = os.path.join(tmp, "fuzzyhome")
        os.makedirs(fuzzy_home)
        write_config(fuzzy_home, "fuzzy_search = true\n")

        # A stand-in for fzf that records what it was handed and answers at once.
        fakebin = os.path.join(tmp, "fzfbin")
        os.makedirs(fakebin)
        fake_fzf = os.path.join(fakebin, "fzf")
        with open(fake_fzf, "w") as handle:
            handle.write(
                "#!/bin/sh\n"
                'printf "%s\\n" "$@" > "$JK_FAKE_FZF_ARGS"\n'
                'cat > "$JK_FAKE_FZF_CANDIDATES"\n'
                'printf "%s\\n" "$JK_FAKE_FZF_PICK"\n'
            )
        os.chmod(fake_fzf, 0o755)
        fzf_env = {
            "HOME": fuzzy_home,
            "PATH": fakebin + ":/usr/bin:/bin",
            "JK_FAKE_FZF_ARGS": os.path.join(tmp, "fzf-args"),
            "JK_FAKE_FZF_CANDIDATES": os.path.join(tmp, "fzf-candidates"),
        }

        # Without the config entry, f must do nothing at all.
        session = Session(binary, cwd=fixture)
        try:
            before = session.screen().text()
            session.send(["f"])
            check(
                "f is unbound while fuzzy_search is false",
                session.screen().text() == before,
                session.screen().text()[-200:],
            )
            check("and the browser keeps running", session.stays_alive())
            session.send([*QUIT])
            check("quits after an unbound f", session.exits())
        finally:
            session.close()

        session = Session(binary, cwd=fixture, env={**fzf_env, "JK_FAKE_FZF_PICK": "beta/"})
        try:
            session.send(["f"])
            session.drain(0.8)
            screen = session.screen().text()
            check("f runs fzf and keeps jk alive", session.stays_alive())
            check(
                "a picked directory is entered in place",
                "/beta" in screen and "0 items" in screen,
                screen[-300:],
            )
            check(
                "entering from fzf hands nothing to the shell",
                session.capture.handover() == "",
                repr(session.capture.handover()),
            )
            with open(fzf_env["JK_FAKE_FZF_ARGS"]) as handle:
                fzf_args = handle.read().split()
            check(
                "fzf gets a bottom window of at most 40% of the screen",
                fzf_args[:2] == ["--height", "12"],
                fzf_args,
            )
            check(
                "fzf is told to keep a stable layout",
                "default" in fzf_args and "none" in fzf_args,
                fzf_args,
            )
            check("fzf gets the f: prompt", "f:" in fzf_args, fzf_args)
            check(
                "fzf gets ctrl-n / ctrl-p for the list",
                "ctrl-n:down,ctrl-p:up" in fzf_args,
                fzf_args,
            )
            with open(fzf_env["JK_FAKE_FZF_CANDIDATES"]) as handle:
                candidates = handle.read().split()
            check(
                "the whole tree is handed to fzf",
                candidates
                == ["alpha/", "alpha/inner.txt", "beta/", "blob.bin", "note.txt"],
                candidates,
            )
            session.send([*QUIT])
            check("quits after using fzf", session.exits())
        finally:
            session.close()

        # A picked file no editor can open reveals its directory instead of
        # handing a useless path back to the shell.
        picks = os.path.join(tmp, "picks")
        os.makedirs(os.path.join(picks, "sub"))
        with open(os.path.join(picks, "sub", "deep.bin"), "wb") as handle:
            handle.write(b"\x00\x01")
        with open(os.path.join(picks, "blob.bin"), "wb") as handle:
            handle.write(b"\x00\x01")
        with open(os.path.join(picks, "text.txt"), "w") as handle:
            handle.write("hi\n")

        session = Session(binary, cwd=picks, env={**fzf_env, "JK_FAKE_FZF_PICK": "blob.bin"})
        try:
            session.send(["f"])
            session.drain(0.8)
            screen = session.screen().text()
            check("a non-text pick keeps jk running", session.stays_alive())
            check(
                "a non-text pick shows the file's directory",
                "not a text file" in screen,
                screen[-250:],
            )
            check("and selects the file", "blob.bin" in screen, screen[-250:])
            check(
                "nothing is handed to the shell",
                session.capture.handover() == "",
                repr(session.capture.handover()),
            )
            session.send([*QUIT])
            check("quits after a non-text pick", session.exits())
        finally:
            session.close()

        session = Session(binary, cwd=picks, env={**fzf_env, "JK_FAKE_FZF_PICK": "sub/deep.bin"})
        try:
            session.send(["f"])
            session.drain(0.8)
            screen = session.screen().text()
            check(
                "a nested non-text pick reveals its directory",
                "/sub" in screen and "deep.bin" in screen,
                screen[-300:],
            )
            check("jk stays alive there", session.stays_alive())
            session.send([*QUIT])
            check("quits after a nested pick", session.exits())
        finally:
            session.close()

        # A picked text file still replaces jk with the editor.
        pick_editor = os.path.join(tmp, "pick-editor.sh")
        pick_marker = os.path.join(tmp, "pick-editor-ran")
        with open(pick_editor, "w") as handle:
            handle.write("#!/bin/sh\ntouch %s\nexit 0\n" % pick_marker)
        os.chmod(pick_editor, 0o755)
        code, capture = run(
            binary,
            ["f"],
            cwd=picks,
            env={**fzf_env, "JK_FAKE_FZF_PICK": "text.txt", "EDITOR": pick_editor},
        )
        check("a picked text file still opens the editor", os.path.isfile(pick_marker))
        check("and jk exits with the editor", code == 0)

        # `[fzf] height` caps how much of the screen the finder may take.
        height_home = os.path.join(tmp, "fzfheight")
        os.makedirs(height_home)
        write_config(height_home, "fuzzy_search = true\n[fzf]\nheight = 20\n")
        session = Session(
            binary,
            cwd=fixture,
            env={**fzf_env, "HOME": height_home, "JK_FAKE_FZF_PICK": "beta/"},
        )
        try:
            session.send(["f"])
            session.drain(0.8)
            with open(fzf_env["JK_FAKE_FZF_ARGS"]) as handle:
                fzf_args = handle.read().split()
            check(
                "the configured maximum height is used",
                fzf_args[:2] == ["--height", "6"],
                fzf_args,
            )
            session.send([*QUIT])
            check("quits after a custom height", session.exits())
        finally:
            session.close()

        empty_bin = os.path.join(tmp, "emptybin")
        os.makedirs(empty_bin)
        session = Session(binary, cwd=fixture, env={"HOME": fuzzy_home, "PATH": empty_bin})
        try:
            session.send(["f"])
            screen = session.screen().text()
            check("a missing fzf is reported", "fzf not found" in screen, screen[-200:])
            check("nothing else happens", session.stays_alive())
            session.send([*QUIT])
            check("quits after a missing fzf", session.exits())
        finally:
            session.close()

        empty_dir = os.path.join(tmp, "emptydir")
        os.makedirs(empty_dir)
        session = Session(binary, cwd=empty_dir, env={**fzf_env})
        try:
            session.send(["f"], wait=0.8)
            screen = session.screen().text()
            check(
                "an empty tree says there is nothing to search",
                "nothing here to search" in screen,
                screen[-200:],
            )
            check("and the browser keeps running", session.stays_alive())
            session.send([*QUIT])
            check("quits after searching an empty tree", session.exits())
        finally:
            session.close()

        # The real thing, when it is installed: the finder has to sit on the
        # bottom rows, shrink with the filter, and give the rows back to jk.
        if shutil.which("fzf"):
            tall = os.path.join(tmp, "tall")
            os.makedirs(tall)
            for number in range(1, 31):
                with open(os.path.join(tall, "item%02d.txt" % number), "w") as handle:
                    handle.write("x\n")

            session = Session(binary, cwd=tall, env={"HOME": fuzzy_home})
            try:
                session.send(["f"], wait=1.2)
                lines = session.screen().lines()
                check("the finder sits on the bottom rows", lines[-1].startswith("f:"), lines[-1])
                check("jk keeps the rows above it", "┌" in lines[0], lines[0])
                wide = sum(1 for line in lines if "▌" in line)

                session.send(["item05"], wait=1.0)
                lines = session.screen().lines()
                narrow = sum(1 for line in lines if "▌" in line)
                check(
                    "the finder shrinks while the filter narrows",
                    narrow < wide,
                    f"{wide} -> {narrow}",
                )
                check(
                    "the rows it gives up are jk's again",
                    "item" in "\n".join(lines[18:28]),
                    "\n".join(lines[18:28]),
                )
                session.send(["\x1b"], wait=0.8)
                lines = session.screen().lines()
                check(
                    "leaving the finder restores the browser",
                    "j/k move" in lines[-1],
                    lines[-1],
                )
                check("jk is still running", session.stays_alive())
                session.send([*QUIT])
                check("quits after the finder", session.exits())
            finally:
                session.close()

            session = Session(binary, cwd=fixture, env={"HOME": fuzzy_home})
            try:
                session.send(["f"], wait=1.2)
                session.send(["beta"], wait=0.8)
                session.send(["\r"], wait=1.2)
                screen = session.screen().text()
                check(
                    "a directory picked in the finder is entered",
                    "/beta" in screen and "0 items" in screen,
                    screen[-200:],
                )
                check("jk stays alive", session.stays_alive())
                session.send([*QUIT])
                check("quits after picking a directory", session.exits())
            finally:
                session.close()
        else:
            print("  SKIP  fzf is not installed")

        print("\n# returning from the editor")
        back_home = os.path.join(tmp, "backhome")
        os.makedirs(back_home)
        write_config(back_home, "return_after_edit = true\n")
        back_fixture = os.path.join(tmp, "backfix")
        os.makedirs(back_fixture)
        with open(os.path.join(back_fixture, "note.txt"), "w") as handle:
            handle.write("alpha\nbeta\ngamma\n")
        with open(os.path.join(back_fixture, "blob.bin"), "wb") as handle:
            handle.write(b"\x00\x01")

        back_editor = os.path.join(tmp, "back-editor.sh")
        back_marker = os.path.join(tmp, "back-editor-ran")
        with open(back_editor, "w") as handle:
            handle.write(
                "#!/bin/sh\ntouch %s\nprintf 'extra line\\n' >> \"$1\"\nexit 0\n" % back_marker
            )
        os.chmod(back_editor, 0o755)

        session = Session(binary, cwd=back_fixture, env={"HOME": back_home, "EDITOR": back_editor})
        try:
            session.send(["G"])  # note.txt
            session.send(["\r"], wait=1.2)
            check("the editor runs as a child", os.path.isfile(back_marker))
            check("jk comes back after the editor", session.stays_alive())
            screen = session.screen().text()
            check("the browser is redrawn", "j/k move" in screen, screen[-200:])
            check(
                "the directory is reloaded with the new size",
                "28B" in screen,
                screen[-300:],
            )
            check("the preview shows the edit", "extra line" in screen, screen[-400:])
            session.send([*QUIT])
            check("quits after coming back", session.exits())
        finally:
            session.close()

        # A missing editor only reports an error: jk stays up.
        back_bin = os.path.join(tmp, "backbin")
        os.makedirs(back_bin)
        session = Session(
            binary,
            cwd=back_fixture,
            env={"HOME": back_home, "EDITOR": "/nonexistent/editor-xyz", "PATH": back_bin},
        )
        try:
            session.send(["G"])
            session.send(["\r"], wait=1.0)
            screen = session.screen().text()
            check("a missing editor is reported", "no usable editor" in screen, screen[-300:])
            check("and jk keeps running", session.stays_alive())
            session.send([*QUIT])
            check("quits after the missing editor", session.exits())
        finally:
            session.close()

        # Openers also come back to jk when the option is on.
        open_home = os.path.join(tmp, "backopenhome")
        os.makedirs(open_home)
        open_marker = os.path.join(tmp, "back-opener-ran")
        opener = os.path.join(tmp, "back-opener.sh")
        with open(opener, "w") as handle:
            handle.write("#!/bin/sh\ntouch %s\nexit 0\n" % open_marker)
        os.chmod(opener, 0o755)
        write_config(open_home, "return_after_edit = true\n[openers]\nbin = \"%s\"\n" % opener)
        session = Session(binary, cwd=back_fixture, env={"HOME": open_home})
        try:
            session.send(["g"])  # blob.bin
            session.send(["\r"], wait=1.0)
            check("the opener ran", os.path.isfile(open_marker))
            check("jk comes back after the opener", session.stays_alive())
            session.send([*QUIT])
            check("quits after the opener", session.exits())
        finally:
            session.close()

        # A text file picked in the finder comes back to jk too, instead of
        # leaving the editor in jk's place.
        pick_back_home = os.path.join(tmp, "backfzfhome")
        os.makedirs(pick_back_home)
        write_config(
            pick_back_home,
            "return_after_edit = true\nfuzzy_search = true\n",
        )
        pick_back_editor = os.path.join(tmp, "back-fzf-editor.sh")
        pick_back_marker = os.path.join(tmp, "back-fzf-editor-ran")
        with open(pick_back_editor, "w") as handle:
            handle.write("#!/bin/sh\ntouch %s\nexit 0\n" % pick_back_marker)
        os.chmod(pick_back_editor, 0o755)
        session = Session(
            binary,
            cwd=back_fixture,
            env={
                **fzf_env,
                "HOME": pick_back_home,
                "EDITOR": pick_back_editor,
                "JK_FAKE_FZF_PICK": "note.txt",
            },
        )
        try:
            session.send(["f"], wait=1.5)
            check("the picked file opens in the editor", os.path.isfile(pick_back_marker))
            check("jk comes back after a picked file", session.stays_alive())
            screen = session.screen().text()
            check("the browser is drawn again after the pick", "j/k move" in screen, screen[-200:])
            session.send([*QUIT])
            check("quits after the picked file", session.exits())
        finally:
            session.close()

        print("\n# key help overlay")
        session = Session(binary, cwd=fixture)
        try:
            session.send(["?"], wait=0.6)
            screen = session.screen().text()
            check("? opens the key list", "keys" in screen and "MOVE" in screen, screen[-400:])
            check(
                "the list explains the selection keys",
                "single-row mode" in screen,
                screen[-400:],
            )
            session.send(["G"], wait=0.5)
            screen = session.screen().text()
            check(
                "G scrolls to the last group",
                "press the same key twice" in screen,
                screen[-400:],
            )
            session.send(["\x1b"], wait=0.5)
            screen = session.screen().text()
            check(
                "Esc closes the list",
                "press the same key twice" not in screen,
                screen[-300:],
            )
            check("jk is still running", session.stays_alive())

            session.send(["?"], wait=0.6)
            session.send(["q"], wait=0.5)
            screen = session.screen().text()
            check(
                "q closes the list instead of arming the quit",
                session.stays_alive() and "press q again" not in screen,
                screen[-300:],
            )
            session.send([*QUIT])
            check("quits after the key list", session.exits())
        finally:
            session.close()

        # The editor starts in the directory the file belongs to, not in the
        # directory jk itself was launched from (jk never changes its own cwd).
        nested_home = os.path.join(tmp, "backnestedhome")
        os.makedirs(nested_home)
        write_config(nested_home, "return_after_edit = true\n")
        nested_fixture = os.path.join(tmp, "backnestedfix")
        os.makedirs(os.path.join(nested_fixture, "sub"))
        with open(os.path.join(nested_fixture, "sub", "deep.txt"), "w") as handle:
            handle.write("deep\n")
        cwd_editor = os.path.join(tmp, "cwd-editor.sh")
        cwd_marker = os.path.join(tmp, "cwd-editor-pwd")
        with open(cwd_editor, "w") as handle:
            handle.write("#!/bin/sh\npwd -P > %s\nexit 0\n" % cwd_marker)
        os.chmod(cwd_editor, 0o755)
        session = Session(
            binary,
            cwd=nested_fixture,
            env={"HOME": nested_home, "EDITOR": cwd_editor},
        )
        try:
            session.send(["l"], wait=0.8)  # enter sub/
            session.send(["\r"], wait=1.2)  # deep.txt
            check("the editor ran on the nested file", os.path.isfile(cwd_marker))
            with open(cwd_marker) as handle:
                editor_cwd = handle.read().strip()
            check(
                "the editor starts in the file's directory",
                os.path.realpath(editor_cwd)
                == os.path.realpath(os.path.join(nested_fixture, "sub")),
                editor_cwd,
            )
            session.send([*QUIT])
            check("quits after the nested edit", session.exits())
        finally:
            session.close()

        # The same holds when jk hands its process over to the editor.
        exec_home = os.path.join(tmp, "backexechome")
        os.makedirs(exec_home)
        write_config(exec_home, "")
        exec_editor = os.path.join(tmp, "exec-editor.sh")
        exec_marker = os.path.join(tmp, "exec-editor-pwd")
        with open(exec_editor, "w") as handle:
            handle.write("#!/bin/sh\npwd -P > %s\nexit 0\n" % exec_marker)
        os.chmod(exec_editor, 0o755)
        session = Session(
            binary,
            cwd=nested_fixture,
            env={"HOME": exec_home, "EDITOR": exec_editor},
        )
        try:
            session.send(["l"], wait=0.8)  # enter sub/
            session.send(["\r"], wait=1.2)  # deep.txt: exec replaces jk
            check("the editor replaced jk", session.exits())
            with open(exec_marker) as handle:
                exec_cwd = handle.read().strip()
            check(
                "and it starts in the file's directory too",
                os.path.realpath(exec_cwd)
                == os.path.realpath(os.path.join(nested_fixture, "sub")),
                exec_cwd,
            )
        finally:
            session.close()

        print("\n# start-up arguments")
        result = subprocess.run([binary, "--help"], capture_output=True, text=True)
        check("--help prints usage", result.returncode == 0 and "USAGE" in result.stdout)
        check("--help documents the install target", "/usr/local/bin" in result.stdout)
        check(
            "--help documents the substring search",
            "Search the listing by substring" in result.stdout,
        )
        check("--help documents fuzzy search", "fuzzy_search" in result.stdout)
        check("--help documents the finder height", "[fzf]" in result.stdout)
        check("--help documents jk config", "jk config" in result.stdout)
        result = subprocess.run([binary, "--version"], capture_output=True, text=True)
        check("--version prints a version", result.returncode == 0 and result.stdout.startswith("jk "))

        code, capture = run(binary, QUIT, cwd=fixture)
        check("a plain launch still exits quietly", capture.handover() == "")

        result = subprocess.run([binary, note], capture_output=True)
        check(
            "a file argument echoes its absolute path",
            result.stdout.decode() == note + "\n",
            repr(result.stdout[:80]),
        )
        check("a file argument does not open the TUI", result.returncode == 0)

        result = subprocess.run([binary, "note.txt"], capture_output=True, cwd=fixture)
        check(
            "a relative path is resolved before echoing",
            result.stdout.decode() == note + "\n",
            repr(result.stdout[:80]),
        )

        result = subprocess.run([binary, blob], capture_output=True)
        check(
            "a binary file argument echoes its path too",
            result.stdout.decode() == blob + "\n",
            repr(result.stdout[:80]),
        )

        code, capture = run(binary, QUIT, cwd=fixture, env={"LC_ALL": "C"})
        check("survives a plain C locale", code == 0)

    print()
    if FAILURES:
        print(f"{len(FAILURES)} check(s) failed:")
        for name in FAILURES:
            print(f"  - {name}")
        return 1
    print("all checks passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
