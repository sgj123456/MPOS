"""Validate GETEVENTMSG on a fork stop, then read a seccomp stop's.

The first harness was wrong in two ways: the child never actually forked, so
there was no fork event at all; and the message buffer was a bare c_ulong whose
address of() may not be a stable user pointer. This uses an explicit 8-byte
buffer and a child that really calls fork().
"""

import ctypes
import os
import signal
import time

libc = ctypes.CDLL(None, use_errno=True)
libc.syscall.restype = ctypes.c_long

SYS_seccomp = 317
SYS_gettid = 186
SYS_ptrace = 101
SYS_prctl = 157
SYS_fork = 57
PR_SET_NO_NEW_PRIVS = 38
SET_MODE_FILTER = 1

PTRACE_TRACEME = 0
PTRACE_CONT = 7
PTRACE_SETOPTIONS = 0x4200
PTRACE_GETEVENTMSG = 0x4201
PTRACE_O_TRACEFORK = 0x2
PTRACE_O_TRACESECCOMP = 0x80

LD_W_ABS = 0x20
JMP_JEQ_K = 0x15
RET_K = 0x06


def insn(code, jt, jf, k):
    return bytes([code, 0, jt, jf, k & 0xFF, (k >> 8) & 0xFF, (k >> 16) & 0xFF, (k >> 24) & 0xFF])


def judge_only(nr, action):
    return insn(LD_W_ABS, 0, 0, 0) + insn(JMP_JEQ_K, 0, 1, nr) + insn(RET_K, 0, 0, action) + insn(
        RET_K, 0, 0, 0x7FFF_0000
    )


def do_install(program):
    libc.syscall(SYS_prctl, PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0)
    buf = ctypes.create_string_buffer(program)
    count = len(program) // 8
    header = bytes([count & 0xFF, (count >> 8) & 0xFF]) + b"\0" * 6
    header += ctypes.c_ulong(ctypes.addressof(buf)).value.to_bytes(8, "little")
    return libc.syscall(SYS_seccomp, SET_MODE_FILTER, 0, ctypes.c_char_p(header))


def ptrace(req, pid, addr=0, data=0):
    ctypes.set_errno(0)
    ret = libc.syscall(SYS_ptrace, req, pid, addr, data)
    return ret, ctypes.get_errno()


def read_msg(pid):
    buf = ctypes.create_string_buffer(8)
    base = ctypes.addressof(buf)
    ctypes.memset(base, 0xA5, 8)
    # ctypes promotes a bare Python int to C int (32-bit) when the variadic
    # `syscall` has no argtypes, which truncates a 64-bit pointer and makes the
    # kernel fault - the EFAULT every earlier run of this probe read as "the
    # message is zero". Wrapping it in c_void_p passes the full address.
    ret, errno = ptrace(PTRACE_GETEVENTMSG, pid, 0, ctypes.c_void_p(base))
    val = int.from_bytes(buf.raw, "little")
    return ret, errno, val


def drive(pid, body_after_stop):
    """Wait for the initial SIGSTOP, set options, CONT, then collect stops."""
    _, status = os.waitpid(pid, 0)
    print(f"  initial stop {status:#x}")


# --- fork event ---
r, w = os.pipe()
pid = os.fork()
if pid == 0:
    os.close(r)
    ptrace(PTRACE_TRACEME, 0, 0, 0)
    signal.raise_signal(signal.SIGSTOP)
    child = libc.syscall(SYS_fork)
    os.write(w, f"fork->{child}".encode())
    os.close(w)
    os._exit(0)
os.close(w)
_, status = os.waitpid(pid, 0)
ptrace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACEFORK)
ptrace(PTRACE_CONT, pid, 0, 0)
deadline = time.time() + 5
while time.time() < deadline:
    try:
        wpid, status = os.waitpid(-1, os.WNOHANG)
    except ChildProcessError:
        break
    if wpid == 0:
        time.sleep(0.02)
        continue
    if os.WIFSTOPPED(status):
        event = (status >> 16) & 0xFF
        ret, errno, val = read_msg(wpid)
        print(f"  fork: pid={wpid} stop event={event} GETEVENTMSG ret={ret} errno={errno} msg={val}")
        ptrace(PTRACE_CONT, wpid, 0, 0)
        continue
    print(f"  fork: pid={wpid} ended {status:#x}")
chunks = []
while True:
    c = os.read(r, 4096)
    if not c:
        break
    chunks.append(c)
print("fork child says:", b"".join(chunks).decode())

print()

# --- seccomp event ---
r, w = os.pipe()
pid = os.fork()
if pid == 0:
    os.close(r)
    ptrace(PTRACE_TRACEME, 0, 0, 0)
    signal.raise_signal(signal.SIGSTOP)
    do_install(judge_only(SYS_gettid, 0x7FF0_1234))
    ctypes.set_errno(0)
    got = libc.syscall(SYS_gettid)
    os.write(w, f"gettid ret={got} errno={ctypes.get_errno()}".encode())
    os.close(w)
    os._exit(0)
os.close(w)
_, status = os.waitpid(pid, 0)
print("SETOPTIONS", ptrace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACESECCOMP))
ptrace(PTRACE_CONT, pid, 0, 0)
deadline = time.time() + 5
while time.time() < deadline:
    wpid, status = os.waitpid(pid, os.WNOHANG)
    if wpid == 0:
        time.sleep(0.02)
        continue
    if os.WIFSTOPPED(status):
        event = (status >> 16) & 0xFF
        ret, errno, val = read_msg(pid)
        print(
            f"seccomp: stop event={event} GETEVENTMSG ret={ret} errno={errno} msg={val} (nr={SYS_gettid} data=0x1234)"
        )
        ptrace(PTRACE_CONT, pid, 0, 0)
        continue
    print(f"seccomp: ended {status:#x}")
    break
chunks = []
while True:
    c = os.read(r, 4096)
    if not c:
        break
    chunks.append(c)
print("seccomp child says:", b"".join(chunks).decode())
