# reads and drives a client's windows through the accessibility bus. ui.ts talks to it, in lines of JSON

import ctypes
import json
import os
import select
import sys
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402

APP = "discord-phoenix"


def children(node):
    try:
        return [c for c in (node.get_child_at_index(i) for i in range(node.get_child_count())) if c]
    except Exception:  # it's gone, which happens while the UI changes
        return []


def describe(node):
    try:
        return {"role": node.get_role_name(), "name": node.get_name() or "", "id": node.get_accessible_id() or ""}
    except Exception:
        return None


def tree(node):
    described = describe(node)
    return described and {**described, "children": [t for c in children(node) if (t := tree(c))]}


def apps():
    return [a for a in children(Atspi.get_desktop(0)) if (d := describe(a)) and d["name"] == APP]


def find(want):
    """the first node whose role and ID are what's asked, and whose name starts with it"""

    def search(node):
        d = describe(node)
        if d is None:
            return None
        if all(d[k] == want[k] for k in ("role", "id") if k in want) and d["name"].startswith(want.get("name", "")):
            return node
        return next((found for c in children(node) if (found := search(c))), None)

    return next((found for a in apps() if (found := search(a))), None)


class Keyboard:
    """a keyboard plugged into gamescope, through libei"""

    KEYBOARD = 1 << 2
    CONNECTED, REFUSED, SEAT_ADDED, DEVICE_READY = 1, 2, 3, 8
    # from linux/input-event-codes.h, where keys are numbered along each row
    ROWS = {2: "1234567890-=", 16: "qwertyuiop[]", 30: "asdfghjkl;'", 44: "zxcvbnm,./"}
    CODES = {
        **{key: first + n for first, row in ROWS.items() for n, key in enumerate(row)},
        **{"Escape": 1, "Tab": 15, "Return": 28, "Control": 29, "Shift": 42, " ": 57, "Up": 103, "Down": 108},
    }

    def __init__(self, socket):
        self.ei = ei = ctypes.CDLL("libei.so.1")
        for name in ("ei_new_sender", "ei_get_event", "ei_event_get_seat", "ei_event_get_device", "ei_device_ref"):
            getattr(ei, name).restype = ctypes.c_void_p
        ei.ei_now.restype = ctypes.c_uint64
        self.context = ctypes.c_void_p(ei.ei_new_sender(None))
        if ei.ei_setup_backend_socket(self.context, socket.encode()):
            raise OSError(f"gamescope takes no input at {socket}")
        self.device = None
        deadline = time.monotonic() + 5
        while self.device is None:
            if time.monotonic() > deadline:
                raise TimeoutError("gamescope gave no keyboard")
            select.select([ei.ei_get_fd(self.context)], [], [], 0.1)
            self.receive()
        ei.ei_device_start_emulating(self.device, ctypes.c_uint32(1))

    def receive(self):
        ei = self.ei
        ei.ei_dispatch(self.context)
        while event := ei.ei_get_event(self.context):
            event = ctypes.c_void_p(event)
            kind = ei.ei_event_get_type(event)
            if kind == self.REFUSED:
                raise OSError("gamescope closed the connection")
            if kind == self.SEAT_ADDED:
                seat = ctypes.c_void_p(ei.ei_event_get_seat(event))
                ei.ei_seat_bind_capabilities(seat, ctypes.c_int(self.KEYBOARD), ctypes.c_void_p(None))
            elif kind == self.DEVICE_READY:
                device = ctypes.c_void_p(ei.ei_event_get_device(event))
                if ei.ei_device_has_capability(device, ctypes.c_int(self.KEYBOARD)):
                    self.device = ctypes.c_void_p(ei.ei_device_ref(device))
            ei.ei_event_unref(event)

    def press(self, *keys):
        """holds the keys down in order, then lets them go"""
        unknown = [key for key in keys if key not in self.CODES]
        if unknown:
            raise ValueError(f"there's no key for {unknown}")
        for key, down in [(key, True) for key in keys] + [(key, False) for key in reversed(keys)]:
            self.ei.ei_device_keyboard_key(self.device, ctypes.c_uint32(self.CODES[key]), ctypes.c_bool(down))
            self.ei.ei_device_frame(self.device, ctypes.c_uint64(self.ei.ei_now(self.context)))
            self.receive()
            time.sleep(0.02)


def run(request):
    action = request["action"]
    if action == "tree":
        return [t for a in apps() if (t := tree(a))]
    if action == "press":
        # it's only plugged in once needed, as gamescope isn't up at first
        run.keyboard = run.keyboard or Keyboard(os.environ["LIBEI_SOCKET"])
        for keys in request["keys"]:
            run.keyboard.press(*keys)
        return True
    node = find(request["want"])
    if node is None:
        return None
    if action == "click":
        return node.do_action(0)
    if action == "focus":
        return node.grab_focus()
    if action == "text":
        return Atspi.Text.get_text(node, 0, -1)
    raise ValueError(action)


run.keyboard = None
Atspi.init()
for line in sys.stdin:
    try:
        reply = {"result": run(json.loads(line))}
    except Exception as error:
        reply = {"error": f"{type(error).__name__}: {error}"}
    print(json.dumps(reply), flush=True)
