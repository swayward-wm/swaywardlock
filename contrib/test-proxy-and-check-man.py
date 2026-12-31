#!/usr/bin/env python3
"""Focused stdlib tests for the Wayland test proxy and man-page CLI check."""

import array
import errno
import os
from pathlib import Path
import runpy
import socket
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

CONTRIB = Path(__file__).resolve().parent


class ProxyTests(unittest.TestCase):
    def setUp(self):
        scratch = self.enterContext(tempfile.TemporaryDirectory())
        with patch.dict(os.environ, XDG_RUNTIME_DIR=scratch, WAYLAND_DISPLAY="upstream"):
            with patch("sys.argv", ["wl-inject-finished", f"{scratch}/proxy.log"]):
                self.proxy = runpy.run_path(str(CONTRIB / "wl-inject-finished"))
        self.addCleanup(self.proxy["LOG"].close)

    def socketpair(self):
        left, right = socket.socketpair()
        return self.enterContext(left), self.enterContext(right)

    def open_fd(self):
        fd = os.open(os.devnull, os.O_RDONLY)
        self.addCleanup(self.close_if_open, fd)
        return fd

    @staticmethod
    def close_if_open(fd):
        try:
            os.close(fd)
        except OSError as exc:
            if exc.errno != errno.EBADF:
                raise

    def assert_closed(self, fd):
        with self.assertRaises(OSError) as raised:
            os.fstat(fd)
        self.assertEqual(raised.exception.errno, errno.EBADF)

    def test_forwarding_closes_local_fd_but_delivers_a_live_copy(self):
        sender, receiver = self.socketpair()
        fd = self.open_fd()
        self.proxy["send"](sender, b"message", [fd])
        self.assert_closed(fd)
        data, fds = self.proxy["recv"](receiver)
        for received in fds:
            self.addCleanup(os.close, received)
        self.assertEqual(data, b"message")
        self.assertEqual(len(fds), 1)
        os.fstat(fds[0])

    def test_failed_forwarding_closes_local_fd(self):
        sender, receiver = self.socketpair()
        receiver.close()
        fd = self.open_fd()
        with self.assertRaises(BrokenPipeError):
            self.proxy["send"](sender, b"message", [fd])
        self.assert_closed(fd)

    def test_disconnect_closes_fd_queued_with_incomplete_message(self):
        upstream = self.enterContext(socket.socket(socket.AF_UNIX))
        upstream.bind(self.proxy["UPSTREAM"])
        upstream.listen(1)
        client, peer = self.socketpair()
        fd = self.open_fd()
        real_connect = socket.socket.connect

        def connect_and_queue(sock, address):
            real_connect(sock, address)
            conn, _ = upstream.accept()
            with conn:
                conn.sendmsg([b"partial"], [(socket.SOL_SOCKET, socket.SCM_RIGHTS,
                                           array.array("i", [fd]))])

        received = []
        real_recv = self.proxy["recv"]

        def record_recv(sock):
            data, fds = real_recv(sock)
            received.extend(fds)
            for fd in fds:
                self.addCleanup(self.close_if_open, fd)
            return data, fds

        with patch.object(socket.socket, "connect", connect_and_queue):
            with patch.dict(self.proxy["serve"].__globals__, recv=record_recv):
                self.proxy["serve"](client)
        self.assertEqual(len(received), 1)
        self.assert_closed(received[0])
        self.assertEqual(peer.recv(1), b"")


class CheckManTests(unittest.TestCase):
    def test_reports_silent_scdoc_failure(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            (root / "contrib").mkdir()
            (root / "docs").mkdir()
            script = root / "contrib/check-man"
            script.write_bytes((CONTRIB / "check-man").read_bytes())
            (root / "docs/swaywardlock.1.scd").write_text("# COMMANDS\n*validate*\n# OPTIONS\n*--help*\n")
            binary = root / "swaywardlock"
            binary.write_text("#!/bin/sh\nprintf 'Commands:\n  validate\n\nOptions:\n  --help\n'\n")
            binary.chmod(0o755)
            scdoc = root / "scdoc"
            scdoc.write_text("#!/bin/sh\nexit 1\n")
            scdoc.chmod(0o755)
            result = subprocess.run(
                [sys.executable, script, binary], env={**os.environ, "PATH": scratch},
                capture_output=True, text=True,
            )
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("check-man: scdoc failed", result.stderr)


if __name__ == "__main__":
    unittest.main()
