"""Drive the real create-admin executable through a Unix terminal."""
import os
import pty
import select
import subprocess
import sys
import termios
import time

master, slave = pty.openpty()
original = termios.tcgetattr(slave)
env = os.environ.copy()
password = env.pop("OXSHELF_PTY_PASSWORD").encode()
with subprocess.Popen(
    [sys.argv[1], "bookstack:create-admin", "--email=terminal@example.test",
     "--name=Terminal Admin"],
    stdin=slave, stdout=slave, stderr=slave, env=env,
) as child:
    try:
        log = bytearray()
        deadline = time.monotonic() + 15

        def read_until(marker):
            while marker not in log:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([master], [], [], remaining)[0]:
                    raise RuntimeError("create-admin did not reach expected PTY output")
                log.extend(os.read(master, 4096))

        read_until(b"Password for the new admin")
        assert not termios.tcgetattr(slave)[3] & termios.ECHO
        os.write(master, password + b"\n")
        read_until(b"Admin account configured.")
        assert child.wait(timeout=5) == 0
        assert termios.tcgetattr(slave) == original
        while select.select([master], [], [], 0)[0]:
            log.extend(os.read(master, 4096))
        assert password not in log, "terminal echoed the password"
        sys.stdout.buffer.write(log)
    finally:
        if child.poll() is None:
            child.kill()
os.close(slave)
os.close(master)
