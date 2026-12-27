# Icone do VitralNT (desenho novo): duas laminas de vidro que formam um V sobre um disco escuro.
import zlib,struct,sys,os,math
def poly(p,x,y):
    c=False;j=len(p)-1
    for i in range(len(p)):
        a,b=p[i],p[j]
        if (a[1]>y)!=(b[1]>y) and x<(b[0]-a[0])*(y-a[1])/(b[1]-a[1])+a[0]: c=not c
        j=i
    return c
L=[(.20,.25),(.40,.25),(.60,.80),(.44,.80)]
R=[(.80,.25),(.60,.25),(.40,.80),(.56,.80)]
def mix(a,b,t): return tuple(a[i]+(b[i]-a[i])*t for i in range(3))
def px(x,y):
    d=math.hypot(x-.5,y-.5)
    if d>.485: return (0,0,0,0)
    c=mix((16,44,66),(6,16,34),y)
    if d>.455: c=mix((150,240,255),(60,120,220),y)
    else:
        l,r=poly(L,x,y),poly(R,x,y)
        if l and r: c=(245,253,255)
        elif l: c=mix((70,235,225),(30,150,235),(y-.25)/.55)
        elif r: c=mix((190,150,255),(80,110,250),(y-.25)/.55)
        if math.hypot(x-.5,(y+.42)*.9)<.72 : c=mix(c,(255,255,255),.10)
    return (*c,255)
def render(n):
    ss=4 if n>=128 else 8; out=bytearray()
    for j in range(n):
        for i in range(n):
            s=[0,0,0,0]
            for a in range(ss):
                for b in range(ss):
                    p=px((i+(b+.5)/ss)/n,(j+(a+.5)/ss)/n)
                    if p[3]:
                        for k in range(3): s[k]+=p[k]
                        s[3]+=1
            q=s[3] or 1
            out+=bytes([round(s[0]/q),round(s[1]/q),round(s[2]/q),round(255*s[3]/ss/ss)])
    return bytes(out)
def png(n,d):
    raw=b''.join(b'\0'+d[r*n*4:(r+1)*n*4] for r in range(n))
    ch=lambda t,b:struct.pack('>I',len(b))+t+b+struct.pack('>I',zlib.crc32(t+b))
    return b'\x89PNG\r\n\x1a\n'+ch(b'IHDR',struct.pack('>IIBBBBB',n,n,8,6,0,0,0))+ch(b'IDAT',zlib.compress(raw,9))+ch(b'IEND',b'')
def bmp(n,d):
    px=b''.join(bytes(v for i in range(n) for v in (d[(r*n+i)*4+2],d[(r*n+i)*4+1],d[(r*n+i)*4],d[(r*n+i)*4+3])) for r in reversed(range(n)))
    return struct.pack('<IiiHHIIiiII',40,n,n*2,1,32,0,0,0,0,0,0)+px+bytes(((n+31)//32*4)*n)
def main():
    o=sys.argv[1] if len(sys.argv)>1 else os.path.dirname(os.path.abspath(__file__))
    im=[]
    for n in (16,20,24,32,40,48,64,256):
        d=render(n); im.append((n,png(n,d) if n==256 else bmp(n,d)))
    off=6+16*len(im); h=struct.pack('<HHH',0,1,len(im)); b=b''
    for n,x in im: h+=struct.pack('<BBBBHHII',n%256,n%256,0,0,1,32,len(x),off+len(b)); b+=x
    open(os.path.join(o,'vitralnt.ico'),'wb').write(h+b)
    open(os.path.join(o,'vitralnt-512.png'),'wb').write(png(512,render(512)))
main()
