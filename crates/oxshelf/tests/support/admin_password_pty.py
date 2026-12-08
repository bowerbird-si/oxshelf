"""Drive the real create-admin executable through a Unix terminal."""
import fcntl
import os
import pty
import select
import subprocess
import sys
import termios
import time


def run_pty(exe, email, name, interrupt, password):
    master, slave = pty.openpty()
    original = termios.tcgetattr(slave)
    env = os.environ.copy()
    env.pop("OXSHELF_PTY_PASSWORD", None)

    def make_controlling_tty():
        os.setsid()
        fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

    try:
        with subprocess.Popen(
            [exe, "bookstack:create-admin", f"--email={email}", f"--name={name}"],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env=env,
            preexec_fn=make_controlling_tty,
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
                assert not (termios.tcgetattr(slave)[3] & termios.ECHO), "ECHO was not disabled"
                if interrupt:
                    # Deliver Ctrl-C through the controlling PTY line discipline (SIGINT).
                    os.write(master, b"\x03")
                    status = child.wait(timeout=5)
                    assert status == 130, f"expected exit 130 on Ctrl-C, got {status}"
                    assert termios.tcgetattr(slave) == original, "terminal echo not restored after Ctrl-C"
                    return log
                os.write(master, password + b"\n")
                read_until(b"Admin account configured.")
                assert child.wait(timeout=5) == 0
                assert termios.tcgetattr(slave) == original, "terminal echo not restored after entry"
                while select.select([master], [], [], 0)[0]:
                    log.extend(os.read(master, 4096))
                assert password not in log, "terminal echoed the password"
                return log
            finally:
                if child.poll() is None:
                    child.kill()
    finally:
        os.close(slave)
        os.close(master)


exe = sys.argv[1]
password = os.environ["OXSHELF_PTY_PASSWORD"].encode()
run_pty(exe, "interrupted@example.test", "Interrupted Admin", True, password)
normal_log = run_pty(exe, "terminal@example.test", "Terminal Admin", False, password)
sys.stdout.buffer.write(normal_log)
