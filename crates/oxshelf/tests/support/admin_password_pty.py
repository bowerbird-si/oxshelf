"""Drive the real create-admin executable through a Unix terminal."""
import array
import fcntl
import os
import pty
import select
import signal
import subprocess
import sys
import termios
import time


def assert_input_queue_empty(slave, original):
    # Check FIONREAD and non-canonical readiness so buffered partial lines cannot slip past.
    buf = array.array("i", [0])
    fcntl.ioctl(slave, termios.FIONREAD, buf)
    assert buf[0] == 0, f"expected 0 unread bytes in TTY queue, got {buf[0]}"
    raw = termios.tcgetattr(slave)
    raw[3] &= ~termios.ICANON
    termios.tcsetattr(slave, termios.TCSANOW, raw)
    try:
        ready, _, _ = select.select([slave], [], [], 0.05)
        assert not ready, "unread partial input remained queued on TTY after interruption"
    finally:
        termios.tcsetattr(slave, termios.TCSANOW, original)


def run_pty(exe, email, name, mode, password):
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

                if mode == "sigint_prompt":
                    # Deliver Ctrl-C through the controlling PTY line discipline (SIGINT).
                    os.write(master, b"\x03")
                    status = child.wait(timeout=5)
                    assert status == 130, f"expected exit 130 on Ctrl-C, got {status}"
                    assert termios.tcgetattr(slave) == original, "terminal echo not restored after Ctrl-C"
                    assert_input_queue_empty(slave, original)
                    return log

                if mode == "sigterm_partial":
                    # Type a partial password without newline, then deliver SIGTERM.
                    os.write(master, b"partial-secret-never-submitted")
                    time.sleep(0.15)
                    child.send_signal(signal.SIGTERM)
                    status = child.wait(timeout=5)
                    assert status == 143, f"expected exit 143 on SIGTERM, got {status}"
                    assert termios.tcgetattr(slave) == original, "terminal echo not restored after SIGTERM"
                    assert_input_queue_empty(slave, original)
                    return log

                if mode == "sigint_provisioning":
                    # Submit password so read_password returns and provision_admin reaches the DB lock.
                    os.write(master, password + b"\n")
                    while not (termios.tcgetattr(slave)[3] & termios.ECHO):
                        if time.monotonic() > deadline:
                            raise RuntimeError("terminal echo was not restored after password entry")
                        time.sleep(0.02)
                    # Wait until the parent observes the child blocked on the held DB lock.
                    signal_gate = os.environ["OXSHELF_PTY_SIGNAL_GATE"]
                    while not os.path.exists(signal_gate):
                        if child.poll() is not None:
                            raise RuntimeError(f"create-admin exited before DB lock wait: {child.returncode}")
                        if time.monotonic() > deadline:
                            raise RuntimeError("timed out waiting for parent to observe DB lock wait")
                        time.sleep(0.02)
                    assert child.poll() is None, "create-admin should still be waiting on DB lock"
                    os.write(master, b"\x03")
                    status = child.wait(timeout=5)
                    assert status == 130, f"expected exit 130 during provisioning Ctrl-C, got {status}"
                    assert termios.tcgetattr(slave) == original, "terminal settings changed after provisioning Ctrl-C"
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
mode = sys.argv[2]
password = os.environ["OXSHELF_PTY_PASSWORD"].encode()
if mode == "prompt_and_normal":
    run_pty(exe, "interrupted@example.test", "Interrupted Admin", "sigint_prompt", password)
    run_pty(exe, "sigterm@example.test", "Sigterm Admin", "sigterm_partial", password)
    normal_log = run_pty(exe, "terminal@example.test", "Terminal Admin", "normal", password)
    sys.stdout.buffer.write(normal_log)
elif mode == "locked_provisioning":
    run_pty(exe, "locked-interrupt@example.test", "Locked Admin", "sigint_provisioning", password)
else:
    raise RuntimeError(f"unknown PTY test mode: {mode}")
