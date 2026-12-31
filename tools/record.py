"""Records the real window over a drawn background, for the README. Needs Pillow and ffmpeg.

python tools/record.py speak docs/dictation.webp      a dictation into a message box
python tools/record.py tour docs/panel.webp           the panel going through its pages
python tools/record.py touch docs/touch.webp          pointer and keys on the Settings page
python tools/record.py pages docs/pages.png           photos of the pages, side by side

It shows made-up data, takes no focus and covers a part of the screen for a few seconds.
"""
import ctypes as c, ctypes.wintypes as w, os, subprocess, sys, tempfile, time
from PIL import Image, ImageDraw, ImageFilter, ImageFont, ImageGrab

u = c.windll.user32
u.SetProcessDpiAwarenessContext(c.c_void_p(-4))
u.CreateWindowExW.restype = w.HWND
u.LoadImageW.restype = w.HANDLE
u.SendMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]
u.GetForegroundWindow.restype = u.GetWindow.restype = w.HWND
EXE = os.path.abspath("target/release/examples/gallery.exe")
FONT = "glass/assets/LexendDeca.ttf"
TMP = tempfile.mkdtemp(prefix="tw-record-")


def font(size, weight=400):
    f = ImageFont.truetype(FONT, size)
    f.set_variation_by_axes([weight])
    return f


def rect(h):
    r = w.RECT()
    u.GetWindowRect(w.HWND(h), c.byref(r))
    return r.left, r.top, r.right, r.bottom


def windows(pid):
    found = []

    @c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)
    def each(h, _):
        p = w.DWORD()
        u.GetWindowThreadProcessId(w.HWND(h), c.byref(p))
        if p.value == pid and u.IsWindowVisible(w.HWND(h)):
            found.append(h)
        return 1

    u.EnumWindows(each, 0)
    return found


def pump(seconds):
    end, m = time.time() + seconds, w.MSG()
    while time.time() < end:
        while u.PeekMessageW(c.byref(m), None, 0, 0, 1):
            u.DispatchMessageW(c.byref(m))
        time.sleep(0.005)


class Back:
    """A window that shows one picture and never takes the focus."""

    def __init__(self, image, x, y):
        self.h = u.CreateWindowExW(0x08000088, "STATIC", "TinyWispr recording", 0x9000000E, x, y,
                                   image.width, image.height, None, None, None, None)
        self.box = (x, y, x + image.width, y + image.height)
        self.show(image)

    def show(self, image):
        path = os.path.join(TMP, f"{time.time_ns()}.bmp")
        image.convert("RGB").save(path)
        bitmap = u.LoadImageW(None, path, 0, 0, 0, 0x10)
        u.SendMessageW(w.HWND(self.h), 0x172, 0, bitmap)
        pump(0.03)

    def covered(self, pid):
        """Does a window that is neither ours nor the app's lie over the picture?"""
        a, h = self.box, u.GetWindow(w.HWND(self.h), 3)
        while h:
            p, cloaked = w.DWORD(), w.DWORD()
            u.GetWindowThreadProcessId(w.HWND(h), c.byref(p))
            c.windll.dwmapi.DwmGetWindowAttribute(w.HWND(h), 14, c.byref(cloaked), 4)
            b = rect(h)
            if (p.value not in (pid, os.getpid()) and u.IsWindowVisible(w.HWND(h)) and not cloaked.value
                    and b[0] < a[2] and b[2] > a[0] and b[1] < a[3] and b[3] > a[1]):
                name = c.create_unicode_buffer(64)
                u.GetClassNameW(w.HWND(h), name, 64)
                print("In the way:", name.value, b)
                return True
            h = u.GetWindow(w.HWND(h), 3)
        return False


def film(box, seconds, fps):
    path = os.path.join(TMP, "film.mkv")
    x, y, r, b = box
    p = subprocess.Popen(["ffmpeg", "-y", "-loglevel", "error", "-f", "gdigrab", "-draw_mouse", "0", "-framerate", str(fps),
                          "-offset_x", str(x), "-offset_y", str(y), "-video_size", f"{r - x}x{b - y}", "-t", str(seconds),
                          "-i", "desktop", "-c:v", "libx264rgb", "-preset", "ultrafast", "-crf", "0", path])
    return p, path


def pack(path, out, start, width, fps, quality=78):
    subprocess.check_call(["ffmpeg", "-y", "-loglevel", "error", "-ss", str(start), "-i", path, "-vf",
                           f"fps={fps},scale={width}:-2:flags=lanczos", "-c:v", "libwebp_anim", "-loop", "0", "-quality", str(quality),
                           "-compression_level", "3", out])


def glow(size, dark=True):
    """The app's colours, softly blurred."""
    W, H = size
    k = 8
    base, spots = ("#101c26", [(0.12, 0.1, 0.42, "#313D5A"), (0.85, 0.85, 0.5, "#73628A"), (0.9, 0.05, 0.3, "#183642"), (0.3, 1.0, 0.35, "#1f4a59")]) \
        if dark else ("#EAEAEA", [(0.12, 0.1, 0.42, "#CBC5EA"), (0.85, 0.85, 0.5, "#b9b0e2"), (0.3, 1.0, 0.35, "#d9e4e8")])
    im = Image.new("RGB", (W // k, H // k), base)
    d = ImageDraw.Draw(im)
    for x, y, r, col in spots:
        r = r * W / k * 0.5
        d.ellipse((x * W / k - r, y * H / k - r, x * W / k + r, y * H / k + r), fill=col)
    return im.filter(ImageFilter.GaussianBlur(W / k * 0.09)).resize(size, Image.BICUBIC)


TEXT = ["Can we move the meeting to Thursday? The report needs", "one more day, and I want to read it before we talk."]


def speak(out):
    area = w.RECT()
    u.SystemParametersInfoW(0x30, 0, c.byref(area), 0)
    # Where the gallery puts its made-up text cursor (`Runtime::locate`).
    cx, cy = (area.left + area.right) // 2 - 190, (area.top + area.bottom) // 2
    W, H, ox, oy = 1240, 420, 250, 130
    INK, BOX = "#f2f1f7", "#26282d"

    def scene(held, text):
        im = glow((W, H)).convert("RGBA")
        shade = Image.new("RGBA", im.size)
        ImageDraw.Draw(shade).rounded_rectangle((92, 82, W - 92, 282), 34, fill=(0, 0, 0, 130))
        im.alpha_composite(shade.filter(ImageFilter.GaussianBlur(22)))
        d = ImageDraw.Draw(im)
        d.rounded_rectangle((92, 70, W - 92, 270), 34, fill=BOX, outline="#3b3e46", width=2)
        f = font(27)
        if text:
            for i, line in enumerate(TEXT):
                d.text((ox - 104, oy - 5 + i * 44), line, font=f, fill=INK)
        elif not held:
            d.text((ox + 6, oy + 3), "Write a message", font=f, fill="#80838c")
        if not text:
            d.rectangle((ox - 4, oy, ox - 2, oy + 40), fill=INK)
        d.ellipse((W - 160, 204, W - 112, 252), fill="#73628A")
        d.line((W - 136, 239, W - 136, 218), fill="white", width=4)
        d.line((W - 146, 227, W - 136, 217, W - 126, 227), fill="white", width=4, joint="curve")
        x = W // 2 - 150
        for name, kw in (("Ctrl", 100), ("Space", 180)):
            down = 4 if held else 0
            d.rounded_rectangle((x, 326, x + kw, 380), 13, fill="#0b131b")
            d.rounded_rectangle((x, 318 + down, x + kw, 370 + down), 13, fill="#73628A" if held else "#2c3a49",
                                outline="#9d8db4" if held else "#43556a", width=2)
            d.text((x + kw / 2, 344 + down), name, font=font(21, 500), fill="white", anchor="mm")
            x += kw + 20
        return im

    back = Back(scene(False, False), cx - ox, cy - oy)
    p = None
    try:
        pump(0.3)
        rec, path = film(back.box, 11, 30)
        pump(1.3)
        p = subprocess.Popen([EXE, "--caption", "speak", "--theme", "dark", "--scale", "200"])
        while not windows(p.pid) and p.poll() is None:
            pump(0.01)
        back.show(scene(True, False))
        pump(0.5)
        if back.covered(p.pid):
            raise SystemExit("Another window is in the way")
        while windows(p.pid):
            pump(0.01)
        back.show(scene(False, True))
        while rec.poll() is None:
            pump(0.1)
        if back.covered(p.pid):
            raise SystemExit("Another window is in the way")
        pack(path, out, 0.6, 900, 25)
        print("film", path)
    finally:
        if p and p.poll() is None:
            p.terminate()
        u.DestroyWindow(w.HWND(back.h))


def panel(args, theme, work, move=True):
    """Start the gallery, put a picture behind its window and hand both over."""
    p = subprocess.Popen([EXE, "--theme", theme, "--scale", "200", "--seconds", "6"][: 5 if "--seconds" in args else 7] + args)
    back = None
    try:
        end = time.time() + 4
        while not windows(p.pid) and time.time() < end:
            pump(0.005)
        h = windows(p.pid)[0]
        x, y, r, b = rect(h)
        sw, sh = u.GetSystemMetrics(0), u.GetSystemMetrics(1)
        m = min(70, (sh - (b - y)) // 2)
        x2, y2 = ((sw - (r - x)) // 2, (sh - (b - y)) // 2) if move else (x, y)
        m = min(m, y2, sh - b if not move else m)
        back = Back(glow((r - x + 2 * m, b - y + 2 * m), theme == "dark"), x2 - m, y2 - m)
        u.SetWindowPos(w.HWND(h), w.HWND(-1), x2, y2, 0, 0, 0x11)
        pump(0.05)
        return work(p, back, (x2, y2, x2 + r - x, y2 + b - y))
    finally:
        if p.poll() is None:
            p.terminate()
        if back:
            u.DestroyWindow(w.HWND(back.h))


def tour(out):
    sw, sh = u.GetSystemMetrics(0), u.GetSystemMetrics(1)

    def work(p, back, _):
        rec, path = film(back.box, 5.6, 60)
        while rec.poll() is None:
            pump(0.05)
        if back.covered(p.pid):
            raise SystemExit("Another window is in the way")
        pack(path, out, 0.1, 480, 30, 80)
        print("film", path)

    panel(["--tour", "--anchor", f"{sw // 2},{sh - 1}"], "dark", work, move=False)


def touch(out, theme="dark"):
    """Settings: pass over the rows, flip a switch, open a list and choose from it."""
    def work(p, back, box):
        h = windows(p.pid)[0]
        k = (box[2] - box[0]) / 364
        post = lambda m, wp, x, y: u.PostMessageW(w.HWND(h), m, wp, (int(y * k) << 16) | int(x * k))

        def at(y, wait=0.16, x=150):
            post(0x200, 0, x, y)
            pump(wait)

        def click(y, wait, x=150):
            post(0x200, 0, x, y)
            post(0x201, 1, x, y)
            pump(0.13)
            post(0x202, 0, x, y)
            pump(wait)

        def key(n, wait):
            u.PostMessageW(w.HWND(h), 0x100, n, 0)
            pump(wait)

        rec, path = film(back.box, 8.6, 60)
        pump(1.0)
        for y in (65, 105, 145, 185):
            at(y, 0.17)
        click(225, 0.6)
        click(225, 0.7)
        at(265, 0.35)
        click(265, 0.95)
        at(225, 0.35, 250)
        at(156, 0.35, 250)
        click(190, 0.9, 250)
        click(305, 0.9)
        key(40, 0.3)
        key(40, 0.5)
        key(27, 0.6)
        while rec.poll() is None:
            pump(0.05)
        if back.covered(p.pid):
            raise SystemExit("Another window is in the way")
        pack(path, out, 0.7, 480, 30, 80)
        print("film", path)

    panel(["--page", "settings", "--seconds", "14"], theme, work)


def pages(out):
    shots = []
    for page, theme in (("history", "dark"), ("words", "light"), ("settings", "dark"), ("languages", "light")):
        def work(p, back, box):
            pump(0.9)
            if back.covered(p.pid):
                raise SystemExit("Another window is in the way")
            im = ImageGrab.grab(box, all_screens=True)
            if back.covered(p.pid):
                raise SystemExit("Another window is in the way")
            return im

        im = panel(["--page", page], theme, work).convert("RGBA")
        mask = Image.new("L", (im.width * 4, im.height * 4))
        ImageDraw.Draw(mask).rounded_rectangle((3, 3, mask.width - 4, mask.height - 4), 18 * 8, fill=255)
        im.putalpha(mask.resize(im.size, Image.LANCZOS))
        shots.append(im)
    gap = 44
    W = sum(i.width for i in shots) + gap * 5
    sheet = Image.new("RGBA", (W, shots[0].height + 2 * gap + 20))
    x = gap
    for im in shots:
        shade = Image.new("RGBA", sheet.size)
        shade.paste((10, 20, 30, 120), (x, gap + 14), im.getchannel("A"))
        sheet.alpha_composite(shade.filter(ImageFilter.GaussianBlur(20)))
        sheet.alpha_composite(im, (x, gap))
        x += im.width + gap
    sheet.resize((W * 6 // 10, sheet.height * 6 // 10), Image.LANCZOS).save(out, optimize=True)


{"speak": speak, "tour": tour, "touch": touch, "pages": pages}[sys.argv[1]](*sys.argv[2:])
