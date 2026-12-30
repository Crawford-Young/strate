# send WM_DELETE_WINDOW (what a window manager's close button sends) to windows of a pid
import ctypes as c, ctypes.util, sys, subprocess
X=c.CDLL(ctypes.util.find_library("X11")); X.XOpenDisplay.restype=c.c_void_p
d=c.c_void_p(X.XOpenDisplay(None)); X.XInternAtom.restype=c.c_ulong
prot=X.XInternAtom(d,b"WM_PROTOCOLS",0); dele=X.XInternAtom(d,b"WM_DELETE_WINDOW",0)
class CM(c.Structure): _fields_=[("type",c.c_int),("serial",c.c_ulong),("send",c.c_int),("display",c.c_void_p),("window",c.c_ulong),("message_type",c.c_ulong),("format",c.c_int),("data",c.c_long*5)]
class Ev(c.Union): _fields_=[("cm",CM),("pad",c.c_long*24)]
for w in subprocess.run(["xdotool","search","--onlyvisible","--pid",sys.argv[1]],capture_output=True,text=True).stdout.split():
    e=Ev(); e.cm.type=33; e.cm.window=int(w); e.cm.message_type=prot; e.cm.format=32; e.cm.data[0]=dele; e.cm.display=d
    X.XSendEvent(d,c.c_ulong(int(w)),0,0,c.byref(e)); print("close sent",w)
X.XFlush(d)
