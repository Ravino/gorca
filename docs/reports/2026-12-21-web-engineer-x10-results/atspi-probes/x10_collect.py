import sys, json, time
from gi.repository import Gio, GLib
A="org.a11y.atspi.Accessible"; PROP="org.freedesktop.DBus.Properties"; COL="org.a11y.atspi.Collection"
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
def kids(c,d,p):
    try:
        ch=cs(c,d,p,A,"GetChildren").get_child_value(0)
        return [ch.get_child_value(i).get_child_value(1).get_string() for i in range(ch.n_children())]
    except Exception: return []
addr=sys.argv[1]; bus=connect(addr,True)
root=cs(bus,"org.a11y.atspi.Registry","/org/a11y/atspi/accessible/root",A,"GetChildren").get_child_value(0)
for i in range(root.n_children()):
    d=root.get_child_value(i).get_child_value(0).get_string(); p=root.get_child_value(i).get_child_value(1).get_string()
    nm=S(cs(bus,d,p,PROP,"Get",GLib.Variant("(ss)",(A,"Name"))))
    if not any(x in (nm or "").lower() for x in ("firefox","chromium")): continue
    addr2=cs(bus,d,p,"org.a11y.atspi.Application","GetApplicationBusAddress").get_child_value(0).get_string()
    c=connect(addr2)
    wins=kids(c,d,p)
    for wp in wins[:1]:
        ifaces=cs(c,None,wp,A,"GetInterfaces").get_child_value(0)
        names=[ifaces.get_child_value(j).get_string() for j in range(ifaces.n_children())]
        print("APP",nm,"win",repr(prop(c,None,wp,A,"Name")),"ifaces",names)
        if COL not in names: print(" no collection on frame"); continue
        try:
            rule = GLib.Variant("(aiia{ss}iaiiasib)", ([],0,{},0,[],0,[],0,False))
            propsv = GLib.Variant.new_strv(["Name","ChildCount","Attributes","Description"])
            body = GLib.Variant.new_tuple(rule, propsv)
            t0=time.time()
            v = cs(c,None,wp,COL,"GetTree",body)
            dt=(time.time()-t0)*1000
            arr=v.get_child_value(0)
            print(" GetTree ok nodes=",arr.n_children(),"ms=%.1f"%dt,"bytes=",len(v.print_(False)))
            # print nodes with private/incognito or class/id markers
            for i in range(arr.n_children()):
                e=arr.get_child_value(i)
                ref=e.get_child_value(0); props=e.get_child_value(1)
                nm=""; ch=0; attrs={}
                for j in range(props.n_children()):
                    kv=props.get_child_value(j)
                    k=kv.get_child_value(0).get_string(); val=kv.get_child_value(1).get_variant()
                    if k=="Name":
                        try: nm=val.get_string()
                        except Exception: pass
                    elif k=="ChildCount":
                        try: ch=val.get_int32()
                        except Exception: pass
                    elif k=="Attributes":
                        try:
                            d=val
                            if d.get_type_string()=="a{ss}":
                                n=d.n_children()
                                for q in range(n):
                                    e2=d.get_child_value(q)
                                    attrs[e2.get_child_value(0).get_string()]=e2.get_child_value(1).get_string()
                            else:
                                attrs["_type"]=d.get_type_string()
                        except Exception as ex: attrs["_err"]=str(ex)
                blob=(nm+" "+json.dumps(attrs)).lower()
                if any(x in blob for x in ("priv","incog","browsing","incognito")):
                    print("   HIT",i,nm,attrs)
                if i<8: print("   node",i,repr(nm),ch,attrs)
        except Exception as e:
            print(" GetTree err", e)
