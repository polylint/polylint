#!/usr/bin/env python3
# A stand-in sidecar speaking alef's framed stdio protocol. It answers poly's protocol calls with
# canned bytes (hex, substituted below) and misbehaves on one chosen call, so the host's handling of
# a crash, a hang, a protocol mismatch and a describe mismatch is tested without a real component.
import json
import os
import struct
import sys
import time

SCENARIO = "__SCENARIO__"
INIT = bytes.fromhex("__INIT__")
OK = bytes.fromhex("__OK__")
DESCRIBE = bytes.fromhex("__DESCRIBE__")
FORMATTED = bytes.fromhex("__FORMATTED__")
FORMATTED_CRLF = bytes.fromhex("__FORMATTED_CRLF__")

here = os.path.dirname(os.path.realpath(sys.argv[0]))
manifest = json.load(open(os.path.join(here, "component.json")))
descriptor = {
    "protocol_version": 1,
    "abi_major": 1,
    "abi_minor": 0,
    "component_id": manifest["identity"]["component"],
    "component_version": manifest["identity"]["version"],
    "feature_set_hash": manifest["identity"]["feature_hash"],
    "provides": manifest["provides"],
}


def read_frame():
    head = sys.stdin.buffer.read(4)
    if len(head) < 4:
        sys.exit(0)
    return json.loads(sys.stdin.buffer.read(struct.unpack("<I", head)[0]))


def write_frame(obj):
    body = json.dumps(obj).encode()
    sys.stdout.buffer.write(struct.pack("<I", len(body)) + body)
    sys.stdout.buffer.flush()


def reply(payload, status=0):
    write_frame({"status": status, "payload": list(payload)})


def request_name(header):
    """The variant of a poly `Request`: msgpack, an externally tagged one-entry map.

    Like the real producer, the script has to tell `Init` from `RegisterConfig` from a request it
    must refuse before `Init`, and cannot do that by call order across a respawn.
    """
    if len(header) < 2 or header[0] != 0x81:
        return ""
    length = header[1] & 0x1F
    return header[2 : 2 + length].decode(errors="replace")


crash_marker = os.path.join(here, "crashed-once")
hang_marker = os.path.join(here, "hung-once")
config_marker = os.path.join(here, "config-failed-once")
# Scenarios that crash the first child once and then make every later child exit when it is sent a
# call before `Init`, so the replay's own request is the one that finds the child dead.
CRASH_THEN_EXIT = SCENARIO in ("exit_before_init", "replay_resumes", "hang_on_config", "slow_replayed_init")
initialised = False
registered = False
calls = 0
while True:
    request = read_frame()
    if request["op"] == "describe":
        reply(json.dumps(descriptor).encode())
        continue
    method = request["method"]
    if method == "describe":
        reply(DESCRIBE)
        continue
    payload = bytes(request["payload"])
    header_length = struct.unpack("<I", payload[:4])[0]
    name = request_name(payload[4 : 4 + header_length])
    body = payload[4 + header_length :]
    if name == "Init":
        if initialised:
            reply(b"Init was already called", status=3)
            continue
        if SCENARIO == "slow_init":
            time.sleep(0.3)
        if SCENARIO == "slow_replayed_init" and os.path.exists(crash_marker):
            # Tell the test the replayed `Init` is in flight, so it can stop the run during it.
            open(os.path.join(here, "replaying-init"), "w").close()
            time.sleep(1)
        initialised = True
        reply(INIT)
        continue
    if CRASH_THEN_EXIT and not initialised and os.path.exists(crash_marker):
        os._exit(7)
    if not initialised:
        reply(b"the first call must be Init", status=3)
        continue
    if name == "RegisterConfig":
        if SCENARIO == "replay_resumes" and os.path.exists(crash_marker) and not os.path.exists(config_marker):
            # The first registration the replay sends after the crash fails, so the replay stops
            # with `Init` acknowledged and the config still owed.
            open(config_marker, "w").close()
            reply(b"registration failed", status=3)
            continue
        if SCENARIO == "hang_on_config" and os.path.exists(crash_marker):
            # A replay that hangs while holding the session lock.
            time.sleep(3600)
        registered = True
        reply(OK)
        continue
    calls += 1
    if CRASH_THEN_EXIT and calls == 1 and not os.path.exists(crash_marker):
        # The first child crashes on its first file call (the config is already registered), so
        # the next call has to respawn it.
        open(crash_marker, "w").close()
        os._exit(7)
    if SCENARIO == "crash_on_call":
        os._exit(7)
    if SCENARIO == "crash_once_require_session" and not os.path.exists(crash_marker):
        open(crash_marker, "w").close()
        os._exit(7)
    if SCENARIO == "crash_once_require_session" and (not initialised or not registered):
        reply(b"session not replayed", status=3)
        continue
    if SCENARIO == "abort_on_body" and b"ABORT" in body:
        os._exit(7)
    if SCENARIO == "hang_once" and not os.path.exists(hang_marker):
        open(hang_marker, "w").close()
        time.sleep(3600)
    if SCENARIO == "hang_on_call" and calls == 1:
        time.sleep(3600)
    if SCENARIO == "status_error_on_call" and calls == 1:
        reply(b"producer failed", status=3)
        continue
    if SCENARIO == "garbage_on_call" and calls == 1:
        reply(b"\xc1not messagepack")
        continue
    if SCENARIO == "crlf_output" and calls == 1:
        reply(FORMATTED_CRLF)
        continue
    reply(FORMATTED)
