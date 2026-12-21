import sys, json
from gi.repository import Gio, GLib
A="org.a11y.atspi.Accessible"; PROP="org.freedesktop.DBus.Properties"; DOC="org.a11y.atspi.Document"
def connect(addr,bus=False):
    fl=Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
    if bus: fl|=Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
    return Gio.DBusConnection.new_for_address_sync(addr,fl,None,None)
def cs(c,d,p,i,m,par=None,t=15000): return c.call_sync(d,p,i,m,par,None,Gio.DBusCallFlags.NONE,t,None)
def S(v):
    try: return v.get_child_value(0).get_variant().get_string()
    except Exception:
        try: return v.get_child_value(0).get_string()
        except Exception: return None
def prop(c,d,p,i,n):
    try: return S(cs(c,d,p,PROP,"Get",GLib.Variant("(ss)",(i,n))))
    except Exception: return None
def attrs(c,d,p,iface=A):
    try:
        v=cs(c,d,p,iface,"GetAttributes"); r=v.get_child_value(0); out={}
        for i in range(r.n_children()):
            e=r.get_child_value(i); out[e.get_child_value(0).get_string()]=e.get_child_value(1).get_string()
        return out
    except Exception as e: return {"ERR":str(e)}
def kids(c,d,p):
    try:
        ch=cs(c,d,p,A,"GetChildren").get_child_value(0)
        return [ch.get_child_value(i).get_child_value(1).get_string() for i in range(ch.n_children())]
    except Exception: return []
def parent(c,d,p):
    try:
        v=cs(c,d,p,PROP,"Get",GLib.Variant("(ss)",(A,"Parent"))).get_child_value(0)
        if v.get_type_string()=="v" or v.get_type_string().startswith("v"): v=v.get_variant()
        return v.get_child_value(1).get_string()
    except Exception as e:
        print("   parent err",e); return None
addr=sys.argv[1]; bus=connect(addr,True)
root=cs(bus,"org.a11y.atspi.Registry","/org/a11y/atspi/accessible/root",A,"GetChildren").get_child_value(0)
for i in range(root.n_children()):
    d=root.get_child_value(i).get_child_value(0).get_string(); p=root.get_child_value(i).get_child_value(1).get_string()
    nm=S(cs(bus,d,p,PROP,"Get",GLib.Variant("(ss)",(A,"Name"))))
    if not any(x in (nm or "").lower() for x in ("firefox","chromium")): continue
    addr2=cs(bus,d,p,"org.a11y.atspi.Application","GetApplicationBusAddress").get_child_value(0).get_string()
    c=connect(addr2)
    docs=[]
    stack=[(p,0)]
    while stack and len(docs)<4:
        x,dep=stack.pop()
        role=S(cs(c,None,x,A,"GetRoleName"))
        if role and "document" in role: docs.append(x); continue
        if dep>10: continue
        for k in kids(c,None,x): stack.append((k,dep+1))
    print("APP",nm,"docs",len(docs))
    for docp in docs[:3]:
        print(" DOC")
        cur=docp
        for hop in range(12):
            role=S(cs(c,None,cur,A,"GetRoleName")); n=prop(c,None,cur,A,"Name"); de=prop(c,None,cur,A,"Description")
            at=attrs(c,None,cur)
            print("  %2d %s %r %r attrs=%s" % (hop, role, n, de, {k:v for k,v in at.items() if k in ('class','id','tag','xml-roles','description-from') or 'priv' in str(v).lower() or 'incog' in str(v).lower()}))
            if role=="application": break
            nxt=parent(c,None,cur)
            if not nxt or nxt==cur: break
            cur=nxt
