#!/usr/bin/python3
"""Drives reelgene on a desktop of its own, inside the container.

    inside.py x11|wayland tray|scaling

Starts the desktop, then reelgene once per case. For the tray it does what the
panel does when its icon is used: the same D-Bus calls, so no fake mouse is
needed. For scaling it changes the display's scale as the desktop's settings
do, and measures the window on a picture of the screen. What happened goes to
stderr; stdout is a tar of screenshots and logs, so the container needs
nothing of the host's to write to. Exits 1 if a check failed.
"""

import ctypes
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tarfile
import time

import gi

gi.require_version("Gdk", "3.0")
from gi.repository import Gdk, Gio, GLib  # noqa: E402

HERE = os.path.dirname(os.path.abspath(__file__))
PROGRAM = "/opt/reelgene"
OUT = "/tmp/out"
WIDTH, HEIGHT, PANEL = 1280, 800, 32
if sys.argv[2:] == ["scaling"]:
    WIDTH, HEIGHT = 2560, 1600  # Room for the window at 2x.
# The icon's own blue, `BLUE` in crates/gui/src/icon.rs.
BLUE = (0x25, 0x63, 0xEB)
# In points, all of it (crates/gui/src/gui): what `run` opens the window with,
# the size of its blue Add button, and where Settings is.
SIZE = (860, 600)
ADD, ADD_SIZE = b"\x3b\x82\xf6", (76, 30)
SETTINGS = (800, 74)
# Edges in the lower half of the empty window that go from dark to light from
# one pixel to the next, at 1x. More of them the larger it is drawn; none when
# it is drawn once and then stretched.
EDGES = 566

WATCHER = "org.kde.StatusNotifierWatcher"
ITEM = "org.kde.StatusNotifierItem"
MENU = "com.canonical.dbusmenu"

failed = []
started = []


def say(text):
    print(text, file=sys.stderr, flush=True)


def check(what, passed, detail=""):
    say(f"  {'ok  ' if passed else 'FAIL'}  {what}" + (f"  ({detail})" if detail else ""))
    if not passed:
        failed.append(what)
    return passed


def wait(until, seconds=15):
    """What `until` gives once it is true, else its last answer."""
    end = time.monotonic() + seconds
    while True:
        got = until()
        if got or time.monotonic() > end:
            return got
        time.sleep(0.1)


def start(name, *args, **env):
    log = open(f"{OUT}/{name}.log", "ab")
    p = subprocess.Popen(args, stdout=log, stderr=log, env={**os.environ, **env})
    started.append(p)
    return p


def output(*args):
    return subprocess.run(args, capture_output=True, text=True, timeout=10).stdout


# --- the tray, as a panel sees it -------------------------------------------


def call(dest, path, interface, method, args=None):
    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    got = bus.call_sync(dest, path, interface, method, args, None, 0, 5000, None)
    return got.unpack()


def prop(dest, path, interface, name):
    args = GLib.Variant("(ss)", (interface, name))
    return call(dest, path, "org.freedesktop.DBus.Properties", "Get", args)[0]


def host_is_up():
    try:
        return prop(WATCHER, "/StatusNotifierWatcher", WATCHER, "IsStatusNotifierHostRegistered")
    except GLib.Error:
        return False


class Item:
    """reelgene's entry in the tray."""

    @staticmethod
    def find():
        try:
            names = prop(
                WATCHER, "/StatusNotifierWatcher", WATCHER, "RegisteredStatusNotifierItems"
            )
        except GLib.Error:
            return None
        for name in names:
            dest, slash, path = name.partition("/")
            item = Item(dest, slash + path if slash else "/StatusNotifierItem")
            try:
                if item.prop("Id") == "reelgene":
                    return item
            except GLib.Error:
                pass  # One that has just gone.
        return None

    def __init__(self, dest, path):
        self.dest, self.path = dest, path

    def prop(self, name):
        return prop(self.dest, self.path, ITEM, name)

    def click(self):
        call(self.dest, self.path, ITEM, "Activate", GLib.Variant("(ii)", (0, 0)))

    def menu(self):
        """The labels shown, with their ids, in order."""
        args = GLib.Variant("(iias)", (0, -1, []))
        _, (_, _, children) = call(self.dest, self.prop("Menu"), MENU, "GetLayout", args)
        return [(p["label"], i) for i, p, _ in children if p.get("label")]

    def labels(self):
        return [label for label, _ in self.menu()]

    def choose(self, label):
        i = dict(self.menu())[label]
        args = GLib.Variant("(isvu)", (i, "clicked", GLib.Variant("i", 0), 0))
        call(self.dest, self.prop("Menu"), MENU, "Event", args)


# --- the two desktops -------------------------------------------------------


class X11:
    """Xfce: its window manager and its panel, on a display without a screen."""

    env = {"DISPLAY": ":7"}
    daemon = None

    def start(self):
        os.mkdir("/tmp/.X11-unix", mode=0o1777)  # Only root's Xvfb makes it.
        start("xvfb", "Xvfb", ":7", "-screen", "0", f"{WIDTH}x{HEIGHT}x24", "-nolisten", "tcp")
        os.environ.update(self.env, GDK_BACKEND="x11", XDG_CURRENT_DESKTOP="XFCE")
        self.display = wait(lambda: Gdk.Display.open(":7"))
        assert self.display, "Xvfb did not start"
        folder = os.path.expanduser("~/.config/xfce4/xfconf/xfce-perchannel-xml")
        os.makedirs(folder)
        shutil.copy(f"{HERE}/xfce4-panel.xml", folder)
        start("xfwm4", "xfwm4", "--compositor=off")
        self.start_panel()

    def start_panel(self):
        self.panel = start("panel", "xfce4-panel", "--disable-wm-check")

    def window(self):
        """The window's id while it can be seen."""
        for line in output("wmctrl", "-l").splitlines():
            number, _, _, title = line.split(None, 3)
            if title.startswith("reelgene") and "IsViewable" in output("xwininfo", "-id", number):
                return int(number, 16)
        return None

    def in_front(self):
        active = output("xprop", "-root", "_NET_ACTIVE_WINDOW").rpartition("#")[2]
        return self.window() == int(active.split(",")[0] or "0", 16)

    def close(self):
        subprocess.run(["wmctrl", "-c", "reelgene"], check=True)

    def scale(self, to):
        """Said as KDE does, in the X resources, which programs read when they
        start; or, once `settings_daemon` runs, as Xfce's own settings do and
        GNOME's daemon too, which reaches those already running."""
        dpi = str(round(96 * to))
        if self.daemon:
            xfconf = ["xfconf-query", "--channel", "xsettings", "--create", "--type", "int"]
            subprocess.run([*xfconf, "--property", "/Xft/DPI", "--set", dpi], check=True)
        else:
            say_it = ["-set", "RESOURCE_MANAGER", f"Xft.dpi:\t{dpi}\n"]
            subprocess.run(["xprop", "-root", "-f", "RESOURCE_MANAGER", "8s", *say_it], check=True)

    def settings_daemon(self):
        self.daemon = start("xfsettingsd", "xfsettingsd", "--no-daemon", "--replace")
        owned = lambda: "_XSETTINGS_S0" in output("xlsatoms")  # noqa: E731
        assert wait(owned), "no settings daemon"
        time.sleep(1)

    def click(self, x, y):
        """With the X server's own test pointer: as a mouse would."""
        x11, xtst = ctypes.CDLL("libX11.so.6"), ctypes.CDLL("libXtst.so.6")
        x11.XOpenDisplay.restype = ctypes.c_void_p
        display = ctypes.c_void_p(x11.XOpenDisplay(b":7"))
        xtst.XTestFakeMotionEvent(display, -1, x, y, 0)
        x11.XSync(display, 0)
        time.sleep(0.3)
        for down in (1, 0):
            xtst.XTestFakeButtonEvent(display, 1, down, 0)
            x11.XSync(display, 0)
            time.sleep(0.1)
        x11.XCloseDisplay(display)

    def place(self):
        """The window's content on the screen, in pixels: x, y, width, height."""
        said = output("xwininfo", "-id", str(self.window()))
        return tuple(
            int(re.search(rf"{name}:\s+(-?\d+)", said)[1])
            for name in ("Absolute upper-left X", "Absolute upper-left Y", "Width", "Height")
        )

    def picture(self, path):
        root = self.display.get_default_screen().get_root_window()
        Gdk.pixbuf_get_from_window(root, 0, 0, WIDTH, HEIGHT).savev(path, "png", [], [])


class Wayland:
    """sway with waybar, drawn into memory."""

    env = {"WAYLAND_DISPLAY": "wayland-1"}

    def start(self):
        start(
            "sway",
            "sway",
            "--config",
            f"{HERE}/sway.conf",
            WLR_BACKENDS="headless",
            WLR_LIBINPUT_NO_DEVICES="1",
            WLR_RENDERER="pixman",
        )
        run = os.environ["XDG_RUNTIME_DIR"]
        os.environ.update(self.env, GDK_BACKEND="wayland", XDG_CURRENT_DESKTOP="sway")
        assert wait(lambda: os.path.exists(f"{run}/wayland-1")), "sway did not start"
        sock = wait(lambda: [f for f in os.listdir(run) if f.startswith("sway-ipc.")])
        os.environ["SWAYSOCK"] = f"{run}/{sock[0]}"
        screen = f"output HEADLESS-1 resolution {WIDTH}x{HEIGHT}"
        subprocess.run(["swaymsg", "--quiet", screen], check=True)
        self.start_panel()

    def start_panel(self):
        self.panel = start(
            "panel", "waybar", "--config", f"{HERE}/waybar.json", "--style", f"{HERE}/waybar.css"
        )

    def node(self):
        def walk(node):
            if node.get("app_id") == "reelgene":
                return node
            for child in node["nodes"] + node["floating_nodes"]:
                if found := walk(child):
                    return found
            return None

        return walk(json.loads(output("swaymsg", "-t", "get_tree", "-r")))

    def window(self):
        node = self.node()
        return node and node["visible"] and node["id"]

    def in_front(self):
        node = self.node()
        return bool(node and node["focused"])

    def close(self):
        subprocess.run(["swaymsg", "--quiet", '[app_id="^reelgene$"] kill'], check=True)

    click = None  # sway without a real mouse gives its windows no pointer.

    def scale(self, to):
        self.factor = to
        subprocess.run(["swaymsg", "--quiet", f"output HEADLESS-1 scale {to}"], check=True)
        # It leaves an open window where it was, now half off the screen.
        move = '[app_id="^reelgene$"] move position 40 60'
        subprocess.run(["swaymsg", "--quiet", move], capture_output=True)

    def place(self):
        """The window's content on the screen, in pixels: x, y, width, height."""
        node = self.node()
        (x, y), inside = (node["rect"][k] for k in "xy"), node["window_rect"]
        points = (x + inside["x"], y + inside["y"], inside["width"], inside["height"])
        return tuple(round(p * self.factor) for p in points)

    def picture(self, path):
        subprocess.run(["grim", path], check=True)


# --- reelgene ---------------------------------------------------------------


class Reelgene:
    """One reelgene with a data folder of its own; `settings` go in its file."""

    def __init__(self, name, **settings):
        self.name = name
        self.home = f"/tmp/home/{name}"
        os.makedirs(self.home)
        with open(f"{self.home}/settings.json", "w") as f:
            json.dump({"language": "en", "sound": False, **settings}, f)
        self.process = self.run()

    def run(self, **env):
        return start(f"reelgene-{self.name}", PROGRAM, REELGENE_HOME=self.home, **env)

    def alive(self):
        return self.process.poll() is None

    def exit(self, seconds=20):
        """Its exit code, `None` while it still runs."""
        wait(lambda: not self.alive(), seconds)
        return self.process.poll()

    def stop(self):
        if self.alive():
            self.process.kill()
            self.process.wait()


def shot(desktop, name):
    time.sleep(0.7)  # Let the panel and the window draw.
    path = f"{OUT}/{name}.png"
    desktop.picture(path)
    return path


def icon_drawn(desktop, name):
    """Whether the panel's right end, where the tray is, shows the icon."""
    from gi.repository import GdkPixbuf

    def blue():
        picture = GdkPixbuf.Pixbuf.new_from_file(shot(desktop, name))
        data, row, n = picture.get_pixels(), picture.get_rowstride(), picture.get_n_channels()
        return sum(
            all(abs(data[y * row + x * n + c] - BLUE[c]) < 24 for c in range(3))
            for y in range(PANEL)
            for x in range(WIDTH - 200, WIDTH)
        )

    # A 16-pixel icon is over a hundred blue pixels.
    return wait(lambda: blue() > 60, 8)


# --- the cases --------------------------------------------------------------


def case(title):
    say(f"\n{title}")


def shows_and_hides(desktop):
    case("the icon, closing to the tray, and back")
    r = Reelgene("main")
    check("the window opens", wait(desktop.window, 30))
    item = wait(Item.find)
    if not check("the panel lists reelgene", item):
        return r.stop()
    check("the icon is drawn in the panel", icon_drawn(desktop, "1-window"))
    check("the menu's entries", item.labels() == ["Show reelgene", "Stop", "Quit"], item.labels())

    desktop.close()
    check("closing takes the window away", wait(lambda: not desktop.window()))
    time.sleep(1)
    check("reelgene still runs", r.alive())
    check("the icon stays", icon_drawn(desktop, "2-in-the-tray"))

    item.click()
    check("a click on the icon brings the window back", wait(desktop.window))
    check("it is in front", wait(desktop.in_front, 5))
    shot(desktop, "3-back")

    desktop.close()
    wait(lambda: not desktop.window())
    item.choose("Show reelgene")
    check("the menu's Show brings it back too", wait(desktop.window))

    desktop.close()
    wait(lambda: not desktop.window())
    second = r.run()
    check("starting reelgene again brings it back", wait(desktop.window))
    check("and that second one ends", wait(lambda: second.poll() == 0), second.poll())

    case("Start and Stop from the menu")
    for where in ["with the window open", "from the tray alone"]:
        if where == "from the tray alone":
            desktop.close()
            wait(lambda: not desktop.window())
        for old, new in [("Stop", "Start"), ("Start", "Stop")]:
            if old in item.labels():
                item.choose(old)
            check(f"{old} turns into {new}, {where}", wait(lambda: new in item.labels(), 5))

    case("Quit from the tray alone")
    item.choose("Quit")
    check("reelgene ends without an error", r.exit() == 0, r.process.poll())
    check("the icon goes", wait(lambda: not Item.find()))
    r.stop()


def survives_the_panel(desktop):
    case("the panel restarts while the window is in the tray")
    r = Reelgene("panel")
    wait(desktop.window, 30)
    wait(Item.find)
    desktop.close()
    wait(lambda: not desktop.window())
    desktop.panel.send_signal(signal.SIGKILL)
    desktop.panel.wait()
    wait(lambda: not host_is_up())
    desktop.start_panel()
    check("the panel is back", wait(host_is_up))
    item = wait(Item.find)
    if check("the icon is listed again", item):
        check("and drawn", icon_drawn(desktop, "4-panel-restarted"))
        item.click()
        check("a click still brings the window back", wait(desktop.window))
    r.stop()


def speaks_chinese(desktop):
    case("in Chinese")
    r = Reelgene("chinese", language="zh-TW")
    wait(desktop.window, 30)
    if item := wait(Item.find):
        labels = item.labels()
        check("the menu's entries", labels == ["顯示 reelgene", "停止", "結束"], labels)
        shot(desktop, "5-chinese")
        item.choose("結束")
        check("quits with the window open", r.exit() == 0, r.process.poll())
    r.stop()


def may_be_told_not_to(desktop):
    case("with closing to the tray switched off")
    r = Reelgene("off", close_to_tray=False)
    wait(desktop.window, 30)
    check("the icon is there all the same", wait(Item.find))
    desktop.close()
    check("closing the window quits", r.exit() == 0, r.process.poll())
    r.stop()


def needs_a_tray(desktop):
    """Last: takes the panel away for good."""
    case("on a desktop that shows no tray icons")
    desktop.panel.kill()
    desktop.panel.wait()
    wait(lambda: not host_is_up())
    r = Reelgene("no-tray")
    check("the window opens", wait(desktop.window, 30))
    desktop.close()
    check("closing the window quits, not hides", r.exit() == 0, r.process.poll())
    r.stop()


def drawn(desktop, name):
    """The window as the screen shows it: the box its Add button fills, and
    how many sharp edges there are (`EDGES`)."""
    from gi.repository import GdkPixbuf

    picture = GdkPixbuf.Pixbuf.new_from_file(shot(desktop, name))
    data, row, n = picture.get_pixels(), picture.get_rowstride(), picture.get_n_channels()
    left, top, width, height = desktop.place()
    width = min(width, picture.get_width() - left)
    height = min(height, picture.get_height() - top)

    def line(y):
        at = (top + y) * row + left * n
        return data[at : at + width * n]

    blue = [y for y in range(height // 4) if ADD in line(y)]
    wide = [(line(y).rfind(ADD) - line(y).find(ADD)) // n + 1 for y in blue]
    edges = 0
    for y in range(height // 2, height):
        green = line(y)[1::n]
        edges += sum(abs(a - b) > 160 for a, b in zip(green, green[1:]))
    return (max(wide, default=0), len(blue)), edges


def looks_right(desktop, scale, name, size=SIZE):
    """The window is `size` points large at `scale`, and drawn for it."""

    def right():
        return all(abs(p - s * scale) <= 2 for p, s in zip(desktop.place()[2:], size))

    wait(right, 8)
    check("the window's size", right(), "{2}x{3} pixels".format(*desktop.place()))
    add, edges = drawn(desktop, name)
    near = all(abs(a - s * scale) <= 0.03 * s * scale + 1 for a, s in zip(add, ADD_SIZE))
    check("text and buttons grow with it", near, f"Add is {add[0]}x{add[1]}")
    check("sharp, not stretched", edges > EDGES * scale / 2, f"{edges} edges")


def scales(desktop):
    for to in (1, 1.25, 1.5, 2):
        case(f"at {to:g}x from the start")
        desktop.scale(to)
        r = Reelgene(f"at-{to:g}")
        check("the window opens", wait(desktop.window, 30))
        looks_right(desktop, to, f"{to:g}x")
        r.stop()

    desktop.scale(1)
    if isinstance(desktop, X11):
        case("changed by a settings daemon while the window is open")
        desktop.settings_daemon()
        r = Reelgene("changing")
        wait(desktop.window, 30)
        # winit 0.30.13 makes the window larger twice then, and draws at the
        # old scale until it is moved: `refresh_dpi_for_monitor` leaves
        # `last_monitor`, where `scale_factor` looks, as it was. Started again
        # it is drawn right, only as large as it had become.
        for to in (1.5, 2):
            desktop.scale(to)
            time.sleep(1)
        check("reelgene still runs", r.alive())
        wait(Item.find).choose("Quit")
        check("and ends without an error", r.exit() == 0, r.process.poll())
        r.process = r.run()
        wait(desktop.window, 30)
        add, _ = drawn(desktop, "daemon-again")
        check("started again, it is drawn for 2x", add == (151, 60), f"Add is {add[0]}x{add[1]}")
        r.stop()
    else:
        case("changed while the window is open")
        r = Reelgene("changing")
        wait(desktop.window, 30)
        for to in (1.5, 2, 1):
            desktop.scale(to)
            say(f"  to {to:g}x")
            looks_right(desktop, to, f"changed-to-{to:g}x")

        case("changed while it is in the tray")
        item = wait(Item.find)
        desktop.close()
        wait(lambda: not desktop.window())
        desktop.scale(1.5)
        item.click()
        check("the window comes back", wait(desktop.window))
        looks_right(desktop, 1.5, "back-at-1.5x")
        item.choose("Quit")
        check("reelgene ends without an error", r.exit() == 0, r.process.poll())

    case("started again: the size it had, not one scaled once more each time")
    desktop.scale(1.5)
    r = Reelgene("again")
    for again, to in enumerate((1.5, 1.5, 2, 1)):
        desktop.scale(to)
        if again:
            r.process = r.run()
        wait(desktop.window, 30)
        say(f"  at {to:g}x")
        looks_right(desktop, to, f"again-{again + 1}")
        wait(Item.find).choose("Quit")
        r.exit()

    case("a screen smaller than the window")
    to = 3  # 853 by 533 points.
    desktop.scale(to)
    r = Reelgene("small")
    wait(desktop.window, 30)
    time.sleep(1)
    _, _, width, height = desktop.place()
    check("the window is no larger", width <= WIDTH and height <= HEIGHT, f"{width}x{height}")
    shot(desktop, "small")
    r.stop()


def clicks_land(desktop):
    case("a mouse click lands where it points, at 1.5x")
    desktop.scale(1.5)
    r = Reelgene("click")
    wait(desktop.window, 30)
    time.sleep(1)
    before, _ = drawn(desktop, "click-before")
    x, y, _, _ = desktop.place()
    desktop.click(*(round(at + p * 1.5) for at, p in zip((x, y), SETTINGS)))
    # An open dialog dims the window behind it, and with it Add's blue.
    dimmed = wait(lambda: drawn(desktop, "click-after")[0] != before, 8)
    check("Settings opens", dimmed)
    r.stop()


def main():
    desktop = {"x11": X11, "wayland": Wayland}[sys.argv[1]]()
    os.makedirs(OUT)
    for folder in ("HOME", "XDG_RUNTIME_DIR"):
        os.makedirs(os.environ[folder], mode=0o700)
    bus = f"unix:path={os.environ['XDG_RUNTIME_DIR']}/bus"
    start("dbus", "dbus-daemon", "--session", "--nofork", f"--address={bus}")
    os.environ["DBUS_SESSION_BUS_ADDRESS"] = bus
    assert wait(lambda: os.path.exists(bus.partition("=")[2])), "no D-Bus"
    try:
        desktop.start()
        assert wait(host_is_up, 30), "the panel shows no tray"
        if sys.argv[2:] == ["scaling"]:
            scales(desktop)
            if desktop.click:
                clicks_land(desktop)
        else:
            shows_and_hides(desktop)
            survives_the_panel(desktop)
            speaks_chinese(desktop)
            may_be_told_not_to(desktop)
            needs_a_tray(desktop)
    except Exception as e:  # Whatever broke, the logs still have to get out.
        check(f"the run itself: {type(e).__name__}: {e}", False)
    finally:
        for p in reversed(started):
            if p.poll() is None:
                p.terminate()
        with tarfile.open(fileobj=sys.stdout.buffer, mode="w|") as tar:
            tar.add(OUT, arcname=".")
    say(f"\n{sys.argv[1]}: " + (f"{len(failed)} FAILED" if failed else "all passed"))
    sys.exit(bool(failed))


main()
