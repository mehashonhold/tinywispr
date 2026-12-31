"""Photograph a lab window over an opaque, nonactivating test background.
python tools/look.py target/release/examples/gallery.exe "--theme light --page history" target/history.png
Use --measure in the argument string for a ten-second sample.
"""
import ctypes as c
import ctypes.wintypes as w
import os
import subprocess
import sys
import time

u = c.windll.user32
g = c.windll.gdi32
u.SetProcessDpiAwarenessContext(c.c_void_p(-4))
u.CreateWindowExW.restype = w.HWND
u.GetForegroundWindow.restype = w.HWND
u.GetWindow.restype = w.HWND
u.GetDC.restype = w.HDC
u.GetWindow.argtypes = [w.HWND,w.UINT]
g.CreateSolidBrush.restype = w.HBRUSH
exe, args = sys.argv[1],sys.argv[2].split()
shot = sys.argv[3] if len(sys.argv)>3 else None
gallery = os.path.basename(exe).lower() == 'gallery.exe'
measure = '--measure' in args or not gallery
fg = u.GetForegroundWindow()
p = subprocess.Popen([os.path.abspath(exe)]+[a for a in args if a not in ('-', '--measure')]+(['--seconds','16'] if gallery and measure else []))
wins = []

def rect(h):
    r = w.RECT()
    u.GetWindowRect(w.HWND(h),c.byref(r))
    return (r.left,r.top,r.right,r.bottom)

@c.WINFUNCTYPE(w.BOOL,w.HWND,w.LPARAM)
def collect(h,_):
    d=w.DWORD()
    u.GetWindowThreadProcessId(w.HWND(h),c.byref(d))
    if d.value==p.pid and u.IsWindowVisible(w.HWND(h)):
        wins.append(h)
    return 1

def background(h,b):
    x,y,r,d=b
    x,y,r,d=x-96,y-96,r+96,d+96
    width,height=r-x,d-y
    bg=u.CreateWindowExW(0x08000088,'STATIC','Test background',0x80000000,x,y,width,height,None,None,None,None)
    if not bg: raise RuntimeError('No test background')
    u.SetWindowPos(w.HWND(bg),w.HWND(h),x,y,width,height,0x0050)
    u.UpdateWindow(w.HWND(bg))
    dc=u.GetDC(w.HWND(bg))
    for j in range(height):
        t=j/height
        if '--caption' in args:
            rgb=(255,255,255) if 'light' in args else (38,40,45)
        else:
            a=max(0,1-t*2)**2
            b2=max(0,2*t-1)**2
            rgb=tuple(round(m+(l-m)*a+(k-m)*b2) for l,m,k in zip((142,122,184),(49,61,90),(95,158,185)))
        brush=g.CreateSolidBrush(rgb[0]+256*rgb[1]+65536*rgb[2])
        u.FillRect(w.HDC(dc),c.byref(w.RECT(0,j,width,j+1)),w.HBRUSH(brush))
        g.DeleteObject(w.HBRUSH(brush))
    if os.getenv('LOOK_TEXT'):
        g.SetBkMode(w.HDC(dc),1)
        g.SetTextColor(w.HDC(dc),0x808080)
        g.CreateFontW.restype=w.HFONT
        g.SelectObject(w.HDC(dc),w.HFONT(g.CreateFontW(-18,0,0,0,400,0,0,0,1,0,0,5,0,'Segoe UI')))
        words=os.getenv('LOOK_TEXT')
        # As a placeholder: starts at the text cursor, in the middle of the live words.
        u.DrawTextW(w.HDC(dc),words,-1,c.byref(w.RECT(96+int(os.getenv('LOOK_TEXT_X','56')),96,width,height-96)),0x24)
    u.ReleaseDC(w.HWND(bg),w.HDC(dc))
    return bg

def safe(bg,h,b):
    if rect(h)!=b or rect(bg)!=(b[0]-96,b[1]-96,b[2]+96,b[3]+96) or not u.IsWindowVisible(w.HWND(bg)): return False
    cur=u.GetWindow(bg,3)
    found=False
    while cur:
        if cur==h: found=True
        elif u.GetWindow(cur,4)==h:
            pid=w.DWORD()
            u.GetWindowThreadProcessId(w.HWND(cur),c.byref(pid))
            if pid.value!=p.pid: return False
        elif u.IsWindowVisible(w.HWND(cur)):
            x,y,r,d=rect(cur)
            if x<b[2] and r>b[0] and y<b[3] and d>b[1]:
                print("overlap",found)
                return False
        cur=u.GetWindow(cur,3)
    return found

def stats():
    class Counters(c.Structure):
        _fields_=[('cb',w.DWORD),('faults',w.DWORD)]+[(k,c.c_size_t) for k in ['peak','working','pp','p','np','n','page','peak_page','private']]
    pc=Counters()
    handle=w.HANDLE(int(p._handle))
    if not c.windll.psapi.GetProcessMemoryInfo(handle,c.byref(pc),c.sizeof(pc)): raise RuntimeError('process exited')
    a,b,k,t=[c.c_ulonglong() for _ in range(4)]
    c.windll.kernel32.GetProcessTimes(handle,*map(c.byref,[a,b,k,t]))
    return pc.private/(2**20),(k.value+t.value)/10000

bg=None
try:
    time.sleep(float(os.getenv('LOOK_WAIT','0.8' if gallery else '4')))
    u.EnumWindows(collect,0)
    print('focus kept',u.GetForegroundWindow()==fg,'windows',list(map(rect,wins)), 'exit',p.poll())
    if not wins: raise RuntimeError('No visible test window')
    h=wins[0]
    b=rect(h)
    if gallery:
        u.SetWindowPos(w.HWND(h),w.HWND(-1),b[0]-130,b[1]-100,0,0,0x11)
        b=rect(h)
    if os.getenv('LOOK_CLICK'):
        for click in os.getenv('LOOK_CLICK').split(';'):
            x,y=map(int,click.split(','))
            for msg in [0x201,0x202]:
                u.PostMessageW(w.HWND(h),msg,0,x+(y<<16))
            time.sleep(.12)
        time.sleep(.52)
    if os.getenv('LOOK_KEY'):
        for key in os.getenv('LOOK_KEY').split(','):
            u.PostMessageW(w.HWND(h),0x100,int(key),0)
            time.sleep(.1)
        time.sleep(.6)
    if shot or gallery:
        from PIL import ImageGrab
        # Make the test backdrop visible before DWM samples a very small glass window.
        if gallery and '--caption' in args: u.ShowWindow(w.HWND(h),0)
        bg=background(h,b)
        if gallery and '--caption' in args:
            c.windll.dwmapi.DwmFlush()
            u.SetWindowPos(w.HWND(h),w.HWND(-1),0,0,0,0,0x53)
        time.sleep(.38)
        if p.poll() is not None: raise RuntimeError("Test window exited")
        if shot:
            if not safe(bg,h,b): raise RuntimeError('Test background covered')
            im=ImageGrab.grab(bbox=b,all_screens=True)
            if not safe(bg,h,b): raise RuntimeError('Test background moved')
            im.save(shot)
    if '--closed' in args:
        u.PostMessageW(w.HWND(h),0x10,0,0)
        time.sleep(.4)
        if u.IsWindowVisible(w.HWND(h)): raise RuntimeError('Window did not close')
        if bg:
            u.DestroyWindow(w.HWND(bg))
            bg=None
    print('private %.2f MiB'%stats()[0])
    if measure:
        start=stats()[1]
        time.sleep(10)
        mem,end=stats()
        print('private %.2f MiB, CPU %.3f ms/10s, %.3f%% of one core'%(mem,end-start,(end-start)/100))
finally:
    if bg: u.DestroyWindow(w.HWND(bg))
    if p.poll() is None:
        if gallery and wins:
            u.PostMessageW(w.HWND(wins[0]),0x12,0,0)
            try: p.wait(1)
            except subprocess.TimeoutExpired: pass
        if p.poll() is None: p.terminate()

