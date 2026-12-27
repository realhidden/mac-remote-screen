/*
 * Boot-stick installer: the disk half of mrsd's install screen (client/src/ui/install.rs), which
 * runs it and reads its output. One fact per line on stdout, errors for people on stderr.
 *
 *   mrs-install disks            disk <name> <sectors>
 *   mrs-install plan wd0         map/keep/add/backup/undo lines, writes nothing
 *   mrs-install install wd0      progress <done> <total> <what>, then done
 *   mrs-install undo wd0         the same, putting back what install replaced
 *   mrs-install sticks           stick <root wedge> <disk>: MRS sticks plugged in, for this CPU
 *   mrs-install bootfiles wd0 sd0 ESP.gz
 *                                bring the installed boot volume up to date: from the Apple-map
 *                                stick sd0 (GPT) or the EFI volume image (MBR). The files of the
 *                                installed root are mrsd's part (client/src/ui/update.rs).
 *
 * No filesystem resize and no changes to an existing bootloader. Every sector install is going to
 * overwrite is first copied to the stick, behind the image, and verified there. The new partitions
 * are published only after verifying their contents.
 * MRS_TEST builds accept regular files only and have no device backend.
 */
#include <sys/types.h>
#include <sys/stat.h>
#ifndef MRS_TEST
#include <sys/param.h>
#include <sys/mount.h>
#include <sys/statvfs.h>
#include <sys/ioctl.h>
#include <sys/disk.h>
#include <sys/disklabel.h>
#include <sys/dkio.h>
#include <sys/sysctl.h>
#endif
#include <err.h>
#include <fcntl.h>
#include <signal.h>
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <zlib.h>

#define CHECK(c, msg) do { if (!(c)) errx(1, "%s", msg); } while (0)
#define BS 512
#ifdef __i386__
#define ROOT_NAME "mrs-root32"
#else
#define ROOT_NAME "mrs-root"
#endif
#define ALIGN_SECTORS 2048
#define MAXPART 128
#define INSTALLED "MacRemoteScreen is already on this drive."
#define NO_SPACE "There is not enough unused space on this drive. Make its system smaller by " \
    "about 1 GB, leave that space empty, then come back."
#define NO_SLOT "This drive cannot take two more partitions (an older style drive holds four main ones)."
#define BAD_MAP "The way this drive is divided up is not one the installer knows, so it will not touch it."
#define NO_MAP "This drive is empty or not set up. The installer only adds itself next to an existing system."
typedef uint8_t byte;
typedef uint64_t lba;
static int src, dst;
static lba capacity;
static struct payload {
    byte entry[BS];
    const char *name;
    lba from, to, count;
    const byte *data;   /* in memory instead of on the stick */
} part[3];
static unsigned np;
static unsigned booted=1;   /* the root this system runs from: right for this CPU */
static int ppc, mbr;
static byte buf[256*1024], checkbuf[sizeof(buf)];

static uint32_t be(const byte *p) {
    return (uint32_t)p[0]<<24 | p[1]<<16 | p[2]<<8 | p[3];
}
static void putbe(byte *p, uint32_t n) {
    p[0]=n>>24; p[1]=n>>16; p[2]=n>>8; p[3]=n;
}
static lba le(const byte *p, unsigned n) {
    lba v=0;
    while (n) v=v*256+p[--n];
    return v;
}
static void putle(byte *p, unsigned n, lba v) {
    while (n--) { *p++=v; v>>=8; }
}
static void fetch(int fd, lba pos, void *data, size_t n) {
    if (pread(fd,data,n,pos*BS)!=(ssize_t)n) errx(1,"read failed at sector %"PRIu64,pos);
}
static lba stick;           /* sectors on the USB stick */
static void store_to(int fd, lba limit, lba pos, const void *data, size_t n) {
    CHECK(n%BS==0 && pos+n/BS<=limit && n<=sizeof(checkbuf),"write outside disk");
    if (pwrite(fd,data,n,pos*BS)!=(ssize_t)n) err(1,"write at sector %"PRIu64,pos);
    fetch(fd,pos,checkbuf,n);
    CHECK(!memcmp(data,checkbuf,n),fd==dst?"The drive did not store the data correctly.":
          "The USB stick did not store the backup correctly. Try another stick.");
}
static void store(lba pos, const void *data, size_t n) { store_to(dst,capacity,pos,data,n); }
static void flush_fd(int fd) {
#ifdef MRS_TEST
    if (fsync(fd)) err(1,"fsync");
#else
    int force=1;
    if (ioctl(fd,DIOCCACHESYNC,&force)) err(1,"disk cache sync");
#endif
}
static void flush_disk(void) { flush_fd(dst); }
static const char *target="test";
static lba work_done, work_total;
static void progress(lba n, const char *what) {
    static unsigned shown=1000;
    static const char *last;
    work_done+=n;
    unsigned permille=work_total?work_done*1000/work_total:0;
    if (permille/5==shown/5 && last==what) return;
    shown=permille; last=what;
    printf("progress %"PRIu64" %"PRIu64" %s\n",work_done,work_total,what);
}
static uint32_t crc(const void *p, unsigned n) { return crc32(0,p,n); }

/* What is on a partition, in words for the picture of the drive. */
static const char *contents(lba start, lba count, unsigned type) {
    byte b[4096];
    if (count>=8 && start+8<=capacity) {
        fetch(dst,start,b,sizeof(b));
        if (!memcmp(b,"LUKS\xba\xbe",6)) return "Linux, encrypted";
        if (!memcmp(b+32,"NXSB",4)) return "macOS";
        if (!memcmp(b+1024,"H+",2) || !memcmp(b+1024,"HX",2) || !memcmp(b+1024,"BD",2)) return "Mac OS";
        if (!memcmp(b+3,"NTFS",4) || !memcmp(b+3,"-FVE-FS-",8)) return "Windows";
        if (b[1080]==0x53 && b[1081]==0xef) return count<4194304?"Linux, startup files":"Linux";
        if (!memcmp(b+4086,"SWAPSPACE2",10)) return "Linux, swap";
        if (!memcmp(b+512,"LABELONE",8)) return "Linux";
        if (!memcmp(b+54,"FAT",3) || !memcmp(b+82,"FAT32",5)) return "startup files";
    }
    return type==0x82||type==0x83||type==0x8e ? "Linux" : type==7 ? "Windows" : "other data";
}
static void keep(lba start, lba count, unsigned type) {
    printf("keep %"PRIu64" %"PRIu64" %s\n",start,count,contents(start,count,type));
}
static int field(const byte *p, const char *s) {
    return !strncmp((const char *)p,s,32);
}

/* A stick has the PowerPC system, the Intel ones, or both (merge-multi.py): then only the half for
 * this Mac counts. */
#ifdef __powerpc__
#define WANT_PPC 1
#elif defined(MRS_TEST)
#define WANT_PPC (getenv("MRS_PPC")!=NULL)
#else
#define WANT_PPC 0
#endif
static void source_map(lba limit) {
    byte h[BS];
    fetch(src,0,h,BS);
    lba total=be(h+4);
    CHECK(be(h)==0x45520200 && total<=limit && total<=2097152,"need an MRS APM USB image");
    fetch(src,1,h,BS);
    CHECK(!memcmp(h,"PM",2) && field(h+48,"Apple_partition_map") &&
          be(h+8)==1 && be(h+12)==63 && (be(h+4)==3 || be(h+4)==4 || be(h+4)==6),"bad USB map");
    unsigned entries=be(h+4), first=2;
    np=entries-1;
    if (entries==6) { first=WANT_PPC?2:4; np=WANT_PPC?2:3; }
    lba last=64;
    for (unsigned i=0;i<np;i++) {
        struct payload *p=&part[i];
        byte *e=p->entry;
        fetch(src,i+first,e,BS);
        p->from=be(e+8); p->count=be(e+12);
        if (!i) ppc=field(e+16,"bootstrap");
        p->name=ppc ? (i?"root":"bootstrap") : (i==0?"MRSBOOT":i==1?"mrs-root":"mrs-root32");
        CHECK(!memcmp(e,"PM",2) && be(e+4)==entries && (!ppc || np==2) &&
              field(e+16,p->name) && field(e+48,!i?"Apple_HFS":ppc?"NetBSD/MACPPC":"Apple_UNIX_SVR2") &&
              be(e+80)==0 && be(e+84)==p->count && p->from>=last && p->count>=32 && p->from+p->count<=total,"bad USB partition");
        last=p->from+p->count;
        if (!i) {
            fetch(src,p->from+2,h,BS);
            CHECK(!memcmp(h,ppc?"BD":"H+",2),"missing boot filesystem");
            fetch(src,last-2,h,BS);
            /* HFS+: made again from the main one while copying (fetch_part). */
            CHECK(!ppc || !memcmp(h,"BD",2),"missing alternate boot header");
        } else {
            fetch(src,p->from+18,h,BS);
            CHECK(be(h+348)==(ppc?0x00011954:0x38200119),"unexpected root filesystem");
            if (ppc) CHECK(be(e+136)==0xabadbabe && be(e+140)==0x01070000 &&
                           be(e+144)==0x80000000,"missing PowerPC root metadata");
        }
    }
}

/* Part of what goes on the disk. A stick can lack the alternate header of its HFS+ volume (an
 * interrupted flash.sh, 2026-12-22); it is a copy of the main one. */
/* The stick's boot volume calls itself "MacRemoteScreen USB" on the Option screen, with a USB
 * stick in the icon. The drive's copy of it gets the plain name and icon: files of the same size
 * (bootpicker/make-icns.py), put over the stick's while copying. */
#define LOOKS "/usr/local/share/bootpicker"
static struct look { const char *name; byte *usb, *disk; size_t size; lba at; } look[]={
    { .name="VolumeIcon.icns" }, { .name="disk_label" }, { .name="disk_label_2x" } };
#define NLOOK (sizeof(look)/sizeof(look[0]))
static byte *slurp(const char *dir, const char *kind, const char *name, size_t *size) {
    char path[256];
    snprintf(path,sizeof(path),"%s/%s/%s",dir,kind,name);
    FILE *f=fopen(path,"rb");
    byte *d=NULL;
    if (!f) return NULL;
    if (!fseek(f,0,SEEK_END) && (*size=ftell(f))>=BS && *size<(1<<20) && (d=malloc(*size))) {
        rewind(f);
        if (fread(d,1,*size,f)!=*size) { free(d); d=NULL; }
    }
    fclose(f);
    return d;
}
static int look_is_at(const struct look *l, lba at) {
    lba n=(l->size+BS-1)/BS;
    byte *d=malloc(n*BS);
    int same=0;
    if (d && at+n<=part[0].count) {
        fetch(src,part[0].from+at,d,n*BS);
        same=!memcmp(d,l->usb,l->size);
    }
    free(d);
    return same;
}
/* Where they are in part[0]. A stick without them is copied as it is. */
static void find_looks(const char *dir) {
    unsigned left=0;
    if (!dir) return;       /* tests */
    for (unsigned i=0;i<NLOOK;i++) {
        size_t disk=0;
        look[i].at=0;
        look[i].usb=slurp(dir,"usb",look[i].name,&look[i].size);
        look[i].disk=slurp(dir,"disk",look[i].name,&disk);
        if (look[i].usb && look[i].disk && disk==look[i].size) left++;
        else look[i].size=0;
    }
    for (lba off=0;left && off<part[0].count;) {
        lba n=part[0].count-off;
        if (n>sizeof(buf)/BS) n=sizeof(buf)/BS;
        fetch(src,part[0].from+off,buf,n*BS);
        for (lba s=0;s<n;s++)
            for (unsigned i=0;i<NLOOK;i++)
                if (look[i].size && !look[i].at && !memcmp(buf+s*BS,look[i].usb,BS) && look_is_at(&look[i],off+s)) {
                    look[i].at=off+s;
                    left--;
                }
        off+=n;
    }
}
static void put_looks(lba off, byte *to, lba n) {
    for (unsigned i=0;i<NLOOK;i++) {
        const struct look *l=&look[i];
        if (!l->at) continue;
        lba a=l->at*BS, b=a+l->size, from=off*BS, end=from+n*BS;
        if (a<from) a=from;
        if (b>end) b=end;
        if (a<b) memcpy(to+(a-from),l->disk+(a-l->at*BS),b-a);
    }
}

static void fetch_part(const struct payload *p, lba off, byte *to, lba n) {
    if (p->data) { memcpy(to,p->data+off*BS,n*BS); return; }
    fetch(src,p->from+off,to,n*BS);
    if (p!=&part[0] || ppc) return;
    put_looks(off,to,n);
    lba alt=p->count-2;
    if (alt<off || alt>=off+n) return;
    byte *h=to+(alt-off)*BS;
    if (memcmp(h,"H+",2)) fetch(src,p->from+2,h,BS);
}

#ifndef MRS_TEST
/* Print the wedges called `name` on disks whose name starts with `disk`. */
static void find_wedge(const char *disk, const char *name, const char *what) {
    char names[1024]={0}, path[64];
    size_t len=sizeof(names)-1;
    if (sysctlbyname("hw.disknames",names,&len,NULL,0)) err(1,"disk names");
    for (char *d=strtok(names," ");d;d=strtok(NULL," ")) {
        struct dkwedge_info w;
        if (strncmp(d,"dk",2)) continue;
        snprintf(path,sizeof(path),"/dev/r%s",d);
        int fd=open(path,O_RDONLY);
        if (fd<0) continue;
        if (!ioctl(fd,DIOCGWEDGEINFO,&w) && !strcmp((char *)w.dkw_wname,name) &&
            !strncmp(w.dkw_parent,disk,strlen(disk)))
            printf("%s %s %s\n",what,d,w.dkw_parent);
        close(fd);
    }
}
#endif

struct range { lba start,end; };
static struct range used[MAXPART];
static unsigned nr;
static void reserve(lba start, lba end, lba first, lba limit) {
    CHECK(start>=first && end>start && end<=limit && nr<MAXPART,BAD_MAP);
    for (unsigned i=0;i<nr;i++)
        CHECK(start>=used[i].end || end<=used[i].start,BAD_MAP);
    used[nr++]=(struct range){start,end};
}
static void ours(lba start, lba count) {
    printf("ours %"PRIu64" %"PRIu64" MacRemoteScreen\n",start,count);
}
static lba layout(lba start) {
    for (unsigned i=0;i<np;i++) {
        if (!ppc) start=(start+ALIGN_SECTORS-1)/ALIGN_SECTORS*ALIGN_SECTORS;
        part[i].to=start;
        start+=part[i].count;
    }
    return start;
}

/* Conventional GPT, 128 entries. Keep the protective MBR, partition GUIDs,
 * attributes, entry indices and both headers' extension bytes intact. */
struct tables {
    byte mbr[BS], primary[BS], backup[BS], entries[MAXPART][128];
};
static struct tables old, next;
static void header(byte *h, lba self, lba other, lba table) {
    uint32_t sum=le(h+16,4);
    putle(h+16,4,0);
    CHECK(!memcmp(h,"EFI PART",8) && le(h+8,4)==65536 && le(h+12,4)==92 &&
          crc(h,92)==sum && le(h+24,8)==self && le(h+32,8)==other &&
          le(h+72,8)==table && le(h+80,4)==MAXPART && le(h+84,4)==128,BAD_MAP);
    putle(h+16,4,sum);
}
static void read_gpt(struct tables *t) {
    fetch(dst,0,t->mbr,BS);
    CHECK(t->mbr[510]==85 && t->mbr[511]==170 && t->mbr[450]==238 &&
          le(t->mbr+454,4)==1 && le(t->mbr+458,4)==capacity-1 &&
          !memcmp(t->mbr+462,(byte[48]){0},48),BAD_MAP);
    fetch(dst,1,t->primary,BS);
    fetch(dst,capacity-1,t->backup,BS);
    header(t->primary,1,capacity-1,2);
    header(t->backup,capacity-1,1,capacity-33);
    fetch(dst,2,t->entries,sizeof(t->entries));
    fetch(dst,capacity-33,buf,sizeof(t->entries));
    uint32_t sum=crc(t->entries,sizeof(t->entries));
    CHECK(!memcmp(t->primary+40,t->backup+40,32) && !memcmp(buf,t->entries,sizeof(t->entries))
          && le(t->primary+88,4)==sum && le(t->backup+88,4)==sum,BAD_MAP);
}
static void plan_gpt(void) {
    static const byte hfs[16]={0,0x53,0x46,0x48,0,0,0xaa,0x11,0xaa,0x11,0,0x30,0x65,0x43,0xec,0xac};
    static const byte ffs[16]={0x5a,0x8d,0xf4,0x49,0x0e,0xb1,0xdc,0x11,0xb9,0x9b,0,0x19,0xd1,0x87,0x96,0x48};
    read_gpt(&old);
    next=old;
    lba first=le(old.primary+40,8), limit=le(old.primary+48,8)+1;
    CHECK(first>=34 && first<limit && limit<=capacity-33,"invalid usable range");
    unsigned slots[3], n=0, here=0;
    for (unsigned i=0;i<MAXPART;i++) {
        byte *e=old.entries[i];
        if (!memcmp(e,(byte[16]){0},16)) {
            if (n<np && !memcmp(e,(byte[128]){0},128)) slots[n++]=i;
            continue;
        }
        reserve(le(e+32,8),le(e+40,8)+1,first,limit);
        char name[37]={0};
        for (unsigned j=0;j<36;j++) name[j]=e[57+j*2]?'?':e[56+j*2];
#ifndef MRS_TEST
        if (!strcmp(name,ROOT_NAME)) find_wedge(target,ROOT_NAME,"installed");
#endif
        if (!strcmp(name,"mrs-root") || !strcmp(name,"mrs-root32") || !strcmp(name,"MRSBOOT")) {
            ours(used[nr-1].start,used[nr-1].end-used[nr-1].start);
            here=1;
            continue;
        }
        keep(used[nr-1].start,used[nr-1].end-used[nr-1].start,0);
    }
    CHECK(!here,INSTALLED);
    CHECK(nr && n==np,nr?NO_SLOT:NO_MAP);
    lba pos=first;
    for (;;) {
        lba end=layout(pos), advance=pos;
        CHECK(end<=limit,NO_SPACE);
        for (unsigned i=0;i<nr;i++)
            if (part[0].to<used[i].end && end>used[i].start && used[i].end>advance)
                advance=used[i].end;
        if (advance==pos) break;
        pos=advance;
    }
    for (unsigned i=0;i<np;i++) {
        byte *e=next.entries[slots[i]];
        memcpy(e,i?ffs:hfs,16);
        arc4random_buf(e+16,16);
        e[23]=(e[23]&15)|64; e[24]=(e[24]&63)|128;
        putle(e+32,8,part[i].to);
        putle(e+40,8,part[i].to+part[i].count-1);
        for (unsigned j=0;part[i].name[j];j++) e[56+2*j]=part[i].name[j];
    }
    for (int i=0;i<2;i++) {
        byte *h=i?next.backup:next.primary;
        putle(h+88,4,crc(next.entries,sizeof(next.entries)));
        putle(h+16,4,0);
        putle(h+16,4,crc(h,92));
    }
}

/* Plain MBR, e.g. a BIOS-booted Linux. Two free primary slots take the layout of the MBR image:
 * a FAT EFI volume with the loader, and the NetBSD root of this CPU, which holds its own kernel
 * and is found through the disklabel in its second sector. The boot code, the active flag, the
 * existing entries and the gap before sector 2048 (GRUB lives there) stay as they are. The map
 * is one sector, so publishing it is a single write. */
static byte mbr_before[BS], mbr_after[BS];
#define ESP_IMAGE "/usr/local/share/mrs-efi.gz"
#define ESP_MAX (64*1024*1024)
static void load_esp(struct payload *p, const char *path) {
#ifdef MRS_TEST
    path=getenv("MRS_ESP");
    CHECK(path,"MRS_ESP");
#endif
    gzFile z=gzopen(path,"rb");
    byte *d=malloc(ESP_MAX);
    CHECK(z && d,"cannot open the EFI volume image");
    int n=gzread(z,d,ESP_MAX);
    CHECK(n>=BS && n<ESP_MAX && n%BS==0 && gzclose(z)==Z_OK,"bad EFI volume image");
    CHECK(d[510]==85 && d[511]==170 && !memcmp(d+54,"FAT16",5),"EFI volume is not FAT16");
    *p=(struct payload){ .name="EFI volume", .count=n/BS, .data=d };
}
static uint16_t label_sum(const byte *l) {
    uint16_t sum=0;
    for (unsigned i=0;i<148+16*le(l+138,2);i+=2) sum^=le(l+i,2);
    return sum;
}
static void check_label(const byte *l) {
    CHECK(le(l,4)==0x82564557 && le(l+132,4)==0x82564557 && le(l+138,2)>=4 &&
          le(l+138,2)<=16 && !label_sum(l) && l[148+12]==7,"root has no usable disklabel");
}
/* Partition offsets in a disklabel count from the start of the disk. */
static void move_label(byte *l, const struct payload *p) {
    check_label(l);
    putle(l+52,4,capacity/le(l+56,4));
    putle(l+60,4,capacity);
    for (int i=0;i<4;i++) {             /* a: root, c: this slice, d: whole disk */
        if (i==1) continue;
        putle(l+148+16*i,4,i==3?capacity:p->count);
        putle(l+148+16*i+4,4,i==3?0:p->to);
    }
    putle(l+136,2,0);
    putle(l+136,2,label_sum(l));
}
/* The logical partitions, for the picture only: what is reserved is the whole extended one. */
static void keep_logicals(lba base, lba count) {
    lba at=base;
    int shown=0;
    for (int n=0;n<32;n++) {
        byte t[BS];
        fetch(dst,at,t,BS);
        if (t[510]!=85 || t[511]!=170) break;
        const byte *e=t+446;
        lba start=at+le(e+8,4), size=le(e+12,4);
        if (e[4] && size && start>=base && start+size<=base+count) { keep(start,size,e[4]); shown=1; }
        lba next=base+le(e+24,4);
        if (!e[20] || next<=at || next>=base+count) break;
        at=next;
    }
    if (!shown) printf("keep %"PRIu64" %"PRIu64" other data\n",base,count);
}
static void plan_mbr(void) {
    fetch(dst,0,mbr_before,BS);
    CHECK(mbr_before[510]==85 && mbr_before[511]==170,NO_MAP);
    byte h[BS];
    fetch(dst,1,h,BS);
    CHECK(memcmp(h,"EFI PART",8),BAD_MAP);
    fetch(dst,capacity-1,h,BS);
    CHECK(memcmp(h,"EFI PART",8),BAD_MAP);
    unsigned slots[2], n=0, efi=0, here=0;
    for (unsigned i=0;i<4;i++) here|=mbr_before[450+16*i]==0xa9;
    for (unsigned i=0;i<4;i++) {
        const byte *e=mbr_before+446+16*i;
        if (!memcmp(e,(byte[16]){0},16)) {
            if (n<2) slots[n++]=i;
            continue;
        }
        CHECK(e[0]==0 || e[0]==128,BAD_MAP);
        CHECK(e[4] && e[4]!=0xee,BAD_MAP);
        efi|=e[4]==0xef;
        reserve(le(e+8,4),le(e+8,4)+le(e+12,4),1,capacity);
        if (here && (e[4]==0xa9 || e[4]==0xef)) ours(le(e+8,4),le(e+12,4));
        else if (e[4]==5 || e[4]==15 || e[4]==0x85) keep_logicals(le(e+8,4),le(e+12,4));
        else keep(le(e+8,4),le(e+12,4),e[4]);
    }
    if (here) {
        printf("installed %sa\n",target);      /* the disklabel in the a9 slice names it */
        errx(1,"%s",INSTALLED);
    }
    CHECK(!efi,"This drive already has a startup (EFI) partition. The installer will not add a second one.");
    CHECK(nr && n==2,nr?NO_SLOT:NO_MAP);
    struct payload root=part[booted];
    fetch(src,root.from+1,h,BS);
    check_label(h);
    load_esp(&part[0],ESP_IMAGE);
    part[1]=root;
    np=2;
    lba pos=ALIGN_SECTORS;
    for (;;) {
        lba end=layout(pos), advance=pos;
        CHECK(end<=capacity,NO_SPACE);
        for (unsigned i=0;i<nr;i++)
            if (part[0].to<used[i].end && end>used[i].start && used[i].end>advance)
                advance=used[i].end;
        if (advance==pos) break;
        pos=advance;
    }
    memcpy(mbr_after,mbr_before,BS);
    for (unsigned i=0;i<2;i++) {
        byte *e=mbr_after+446+16*slots[i];
        memcpy(e,(byte[8]){0,0xfe,0xff,0xff,i?0xa9:0xef,0xfe,0xff,0xff},8);
        putle(e+8,4,part[i].to);
        putle(e+12,4,part[i].count);
    }
}

/* Split one Apple_Free extent. Keep all existing partition numbers, especially
 * the OS volume named by Open Firmware's boot-device. */
static byte apm_before[MAXPART+1][BS], apm_after[MAXPART+1][BS];
static unsigned old_count, new_count;
static void plan_apm(void) {
    fetch(dst,0,apm_before,2*BS);
    byte *map=apm_before[1];
    old_count=be(map+4);
    unsigned room=be(map+12);
    CHECK(be(apm_before[0])==0x45520200 && be(apm_before[0]+4)==capacity &&
          field(map+48,"Apple_partition_map") && be(map+8)==1 && old_count>=3 &&
          old_count<room && room<=MAXPART,BAD_MAP);
    fetch(dst,0,apm_before,(room+1)*BS);
    unsigned slot=0;
    lba required=layout(0);
    for (unsigned i=1;i<=old_count;i++) {
        byte *e=apm_before[i];
        CHECK(!memcmp(e,"PM",2) && be(e+4)==old_count,BAD_MAP);
        lba start=be(e+8), count=be(e+12);
        if (!field(e+48,"Apple_partition_map") && !field(e+48,"Apple_Free")) keep(start,count,0);
        reserve(start,start+count,1,capacity);
        CHECK(!field(e+48,"NetBSD/MACPPC") && !field(e+48,"Apple_UNIX_SVR2") &&
              !field(e+16,"bootstrap"),INSTALLED);
        if (!slot && field(e+48,"Apple_Free") && count>=required && start%8==0) slot=i;
    }
    CHECK(slot,NO_SPACE);
    byte *freepart=apm_before[slot];
    lba end=layout(be(freepart+8)), left=be(freepart+12)-required;
    new_count=old_count+1+(left!=0);
    CHECK(new_count<=room,NO_SLOT);
    memcpy(apm_after,apm_before,sizeof(apm_after));
    for (unsigned i=old_count+1;i<=new_count;i++)
        CHECK(!memcmp(apm_before[i],(byte[BS]){0},BS),"nonempty spare Apple map entry");
    for (unsigned i=0;i<np;i++) {
        byte *e=apm_after[i?old_count+1:slot];
        memcpy(e,part[i].entry,BS);
        putbe(e+8,part[i].to);
    }
    if (left) {
        byte *e=apm_after[new_count];
        memcpy(e,freepart,BS);
        putbe(e+8,end); putbe(e+12,left); putbe(e+84,left);
    }
    for (unsigned i=1;i<=new_count;i++) putbe(apm_after[i]+4,new_count);
    printf("bootstrap %u\n",slot);
}

static void unchanged(void) {
    if (ppc) {
        size_t len=(new_count+1)*BS;
        fetch(dst,0,buf,len);
        CHECK(!memcmp(buf,apm_before,len),"Apple map changed");
    } else if (mbr) {
        fetch(dst,0,buf,BS);
        CHECK(!memcmp(buf,mbr_before,BS),"MBR changed");
    } else {
        struct tables current;
        read_gpt(&current);
        CHECK(!memcmp(&current,&old,sizeof(old)),"GPT changed");
    }
}
static void map_writable(int on) {
#ifdef MRS_TEST
    (void)on;
#else
    if (ioctl(dst,DIOCWLABEL,&on)) err(1,"enable map update");
#endif
}

/* The backup: every sector install overwrites, as it was. It lies on the stick behind the image,
 * at 1 GiB, so writing a newer image to the stick leaves it alone. Records follow each other; each
 * is a header of 8 sectors and then the extents' data, the partition map's first. */
#ifdef MRS_TEST
#define BACKUP_BASE 8192
#else
#define BACKUP_BASE 2097152
#endif
#define HDR 4096
#define HDR_SECTORS (HDR/BS)
enum { KEPT=1, RESTORED=2 };
static struct extent { lba at, count; uint32_t crc; } ex[6];
static unsigned nex, nmap;
static uint32_t map_after;
static lba record_at;

static lba record_size(void) {
    lba n=HDR_SECTORS;
    for (unsigned i=0;i<nex;i++) n+=ex[i].count;
    return (n+7)/8*8;
}
static void write_record(unsigned state) {
    byte h[HDR]={0};
    memcpy(h,"MRSUNDO1",8);
    putle(h+12,4,state); putle(h+16,8,record_size()); putle(h+24,8,capacity);
    putle(h+32,4,nex); putle(h+36,4,nmap); putle(h+40,4,map_after); putle(h+48,8,time(NULL));
    for (unsigned i=0;i<nex;i++) {
        putle(h+64+24*i,8,ex[i].at); putle(h+72+24*i,8,ex[i].count); putle(h+80+24*i,4,ex[i].crc);
    }
    putle(h+8,4,crc(h,HDR));
    store_to(src,stick,record_at,h,HDR);
    flush_fd(src);
}
/* Loads the record at `at` into ex/nex/nmap/map_after. */
static int read_record(lba at, byte h[HDR]) {
    if (at+HDR_SECTORS>stick) return 0;
    fetch(src,at,h,HDR);
    uint32_t sum=le(h+8,4);
    putle(h+8,4,0);
    if (memcmp(h,"MRSUNDO1",8) || crc(h,HDR)!=sum) return 0;
    nex=le(h+32,4); nmap=le(h+36,4); map_after=le(h+40,4);
    if (!nmap || nmap>nex || nex>6) return 0;
    for (unsigned i=0;i<nex;i++)
        ex[i]=(struct extent){le(h+64+24*i,8),le(h+72+24*i,8),le(h+80+24*i,4)};
    return le(h+16,8)==record_size() && at+record_size()<=stick;
}
static uint32_t disk_map_crc(void) {
    uint32_t sum=0;
    for (unsigned i=0;i<nmap;i++) {
        if (ex[i].count*BS>sizeof(buf) || ex[i].at+ex[i].count>capacity) return ~map_after;
        fetch(dst,ex[i].at,buf,ex[i].count*BS);
        sum=crc32(sum,buf,ex[i].count*BS);
    }
    return sum;
}
/* The newest backup of this drive whose partition map is still the one install wrote. Leaves
 * record_at and ex describing it. Without one, record_at is where the next record goes. */
static int find_backup(void) {
    byte h[HDR];
    lba at=BACKUP_BASE, found=0;
    while (read_record(at,h)) {
        unsigned state=le(h+12,4);
        lba after=at+record_size();
        if (state==KEPT && le(h+24,8)==capacity && disk_map_crc()==map_after) found=at;
        if (state==RESTORED && !read_record(after,h)) break;     /* last and used up: reuse */
        at=after;
    }
    record_at=found?found:at;
    return found && read_record(found,h);
}
/* After planning: what install will overwrite, and the checksum of the map it will write. */
static void plan_backup(void) {
    nex=0;
    if (ppc) {
        ex[nex++]=(struct extent){1,new_count,0};
        map_after=crc(apm_after[1],new_count*BS);
    } else if (mbr) {
        ex[nex++]=(struct extent){0,1,0};
        map_after=crc(mbr_after,BS);
    } else {
        ex[nex++]=(struct extent){1,33,0};
        ex[nex++]=(struct extent){capacity-33,33,0};
        map_after=crc32(0,next.primary,BS);
        map_after=crc32(map_after,(byte *)next.entries,sizeof(next.entries));
        map_after=crc32(map_after,(byte *)next.entries,sizeof(next.entries));
        map_after=crc32(map_after,next.backup,BS);
    }
    nmap=nex;
    for (unsigned i=0;i<np;i++) ex[nex++]=(struct extent){part[i].to,part[i].count,0};
    CHECK(record_at+record_size()<=stick,"This USB stick is too small to hold the backup. Use one of 2 GB or more.");
}
static void save_backup(void) {
    lba at=record_at+HDR_SECTORS;
    for (unsigned i=0;i<nex;i++) {
        for (lba off=0;off<ex[i].count;) {
            lba chunk=ex[i].count-off;
            if (chunk>sizeof(buf)/BS) chunk=sizeof(buf)/BS;
            fetch(dst,ex[i].at+off,buf,chunk*BS);
            store_to(src,stick,at,buf,chunk*BS);
            ex[i].crc=crc32(ex[i].crc,buf,chunk*BS);
            off+=chunk; at+=chunk;
            progress(chunk,"Saving a backup to the USB stick");
        }
    }
    flush_fd(src);
    write_record(KEPT);
}
static void undo(void) {
    CHECK(find_backup(),"There is no backup of this drive on the USB stick, or the drive was changed since.");
    work_total=2*(record_size()-HDR_SECTORS);
    /* First prove the whole backup is readable, then write: the map first, so an interruption
     * leaves the old system's drive layout and not a half-restored appliance. */
    for (int writing=0;writing<2;writing++) {
        lba at=record_at+HDR_SECTORS;
        if (writing) map_writable(1);
        for (unsigned i=0;i<nex;i++) {
            uint32_t sum=0;
            CHECK(ex[i].at+ex[i].count<=capacity,"bad backup");
            for (lba off=0;off<ex[i].count;) {
                lba chunk=ex[i].count-off;
                if (chunk>sizeof(buf)/BS) chunk=sizeof(buf)/BS;
                fetch(src,at,buf,chunk*BS);
                sum=crc32(sum,buf,chunk*BS);
                if (writing) store(ex[i].at+off,buf,chunk*BS);
                off+=chunk; at+=chunk;
                progress(chunk,writing?"Putting the drive back as it was":"Checking the backup");
            }
            CHECK(sum==ex[i].crc,"The backup on the USB stick is damaged. The drive was not changed.");
            if (writing) flush_disk();
        }
    }
    map_writable(0);
    write_record(RESTORED);
}
static void commit(void) {
    unchanged();
    for (unsigned i=np;i-- > 0;) {
        for (lba off=0;off<part[i].count;) {
            lba chunk=part[i].count-off;
            if (chunk>sizeof(buf)/BS) chunk=sizeof(buf)/BS;
            fetch_part(&part[i],off,buf,chunk);
            if (mbr && !off) {
                if (i) move_label(buf+BS,&part[i]);
                else putle(buf+28,4,part[i].to);    /* FAT: sectors before the volume */
            }
            store(part[i].to+off,buf,chunk*BS);
            progress(chunk,"Copying MacRemoteScreen");
            off+=chunk;
        }
    }
    flush_disk();
    unchanged();
    map_writable(1);
    if (ppc) {
        store(2,apm_after[2],(new_count-1)*BS);
        store(1,apm_after[1],BS);
    } else if (mbr) {
        store(0,mbr_after,BS);
    } else {
        store(capacity-33,next.entries,sizeof(next.entries));
        store(capacity-1,next.backup,BS);
        flush_disk();
        store(2,next.entries,sizeof(next.entries));
        store(1,next.primary,BS);
    }
    flush_disk();
    map_writable(0);
    if (!ppc && !mbr) {
        struct tables current;
        read_gpt(&current);
        CHECK(!memcmp(&current,&next,sizeof(next)),"GPT verification failed");
    }
}

#ifdef MRS_TEST
static lba geometry(int fd) {
    struct stat s;
    CHECK(!fstat(fd,&s) && S_ISREG(s.st_mode) && s.st_size%BS==0,"regular test files only");
    return s.st_size/BS;
}
#else
static lba geometry(int fd) {
    struct disklabel label;
    if (ioctl(fd,DIOCGDINFO,&label)) err(1,"read disk geometry");
    CHECK(label.d_secsize==BS && label.d_secperunit<UINT32_MAX,"need 512-byte sectors and disk under 2 TiB");
    return label.d_secperunit;
}
/* Only the stick's own root may be mounted from a disk. Returns whether it is writable. */
static int check_mounts(void) {
    struct statvfs *mounts;
    int n=getmntinfo(&mounts,MNT_NOWAIT), root=0, writable=0;
    CHECK(n>0,"cannot check mounts");
    for (int i=0;i<n;i++) {
        if (!strcmp(mounts[i].f_mntonname,"/")) {
            root=1;
            writable=!(mounts[i].f_flag&MNT_RDONLY);
        } else {
            CHECK(strncmp(mounts[i].f_mntfromname,"/dev/",5),"Another drive is in use (mounted).");
        }
    }
    CHECK(root,"cannot identify root mount");
    return writable;
}
/* The root is copied sector by sector, so it must hold still: read-only (and thereby clean)
 * while installing, as rc had it before. -f because daemons may keep a file open for writing. */
static char root_dev[32];
static int remount(const char *how) {
    char cmd[160];
    snprintf(cmd,sizeof(cmd),"/sbin/mount -u %s / 2>/dev/null || /sbin/mount -u %s -t ffs /dev/%s / 2>/dev/null",how,how,root_dev);
    return system(cmd);
}
static void root_writable(void) { remount("-w"); }
static void hold_root(void) {
    if (!check_mounts()) return;
    atexit(root_writable);
    sync();
    if (remount("-r")) remount("-f -r");
    CHECK(!check_mounts(),"The USB stick's system could not be held still for copying. Restart and try again.");
}
static int open_disk(const char *id,int flags) {
    char path[64];
#ifdef __powerpc__
    const char raw='c';
#else
    const char raw='d';
#endif
    snprintf(path,sizeof(path),"/dev/r%s%c",id,raw);
    int fd=open(path,flags|O_NOFOLLOW);
    if (fd<0) err(1,"%s",path);
    struct stat s;
    CHECK(!fstat(fd,&s) && S_ISCHR(s.st_mode),"expected raw disk");
    return fd;
}
static void open_usb(int flags) {
    char root[32]={0}, path[64];
    size_t len=sizeof(root);
    if (sysctlbyname("kern.root_device",root,&len,NULL,0)) err(1,"root device");
    snprintf(root_dev,sizeof(root_dev),"%s",root);
    struct dkwedge_info w;
    int wedge=!strncmp(root,"dk",2);
    if (wedge) {
        snprintf(path,sizeof(path),"/dev/r%s",root);
        int fd=open(path,O_RDONLY);
        if (fd<0 || ioctl(fd,DIOCGWEDGEINFO,&w)) err(1,"root wedge");
        close(fd);
        strlcpy(root,w.dkw_parent,sizeof(root));
    }
    CHECK(!strncmp(root,"sd",2) && root[2] && !root[2+strspn(root+2,"0123456789")],
          "Start this Mac from the USB stick to install.");
    src=open_disk(root,flags);
    source_map(stick=geometry(src));
#ifdef __powerpc__
    CHECK(ppc,"need a PowerPC source");
#else
    CHECK(!ppc && wedge,"need an Intel APM source");
#endif
    if (wedge) {
        int match=0;
        for (unsigned i=1;i<np;i++)
            if ((lba)w.dkw_offset==part[i].from && (lba)w.dkw_size==part[i].count) match=booted=i;
        CHECK(match,"booted root does not match source map");
    }
}
static void list_disks(void) {
    char names[1024]={0};
    size_t len=sizeof(names)-1;
    if (sysctlbyname("hw.disknames",names,&len,NULL,0)) err(1,"disk names");
    for (char *d=strtok(names," ");d;d=strtok(NULL," ")) {
        if (strncmp(d,"wd",2)) continue;
        int fd=open_disk(d,O_RDONLY);
        struct disklabel l;
        if (!ioctl(fd,DIOCGDINFO,&l)) printf("disk %s %"PRIu32"\n",d,l.d_secperunit);
        close(fd);
    }
}
#endif

/* The boot volume of an installed system, chunk by chunk, writing only what differs. */
static void bootfiles(const char *esp, const char *looks) {
    lba at=0, count=0;
    byte m[BS];
    CHECK(!ppc,"not for PowerPC");
    fetch(dst,0,m,BS);
    if (m[450]==0xee) {
        read_gpt(&old);
        for (unsigned i=0;i<MAXPART;i++) {
            byte *e=old.entries[i];
            char name[37]={0};
            for (unsigned j=0;j<36;j++) name[j]=e[56+j*2];
            if (!strcmp(name,"MRSBOOT")) { at=le(e+32,8); count=le(e+40,8)+1-at; }
        }
    } else {
        int root=0;
        for (unsigned i=0;i<4;i++) {
            const byte *e=m+446+16*i;
            if (e[4]==0xa9) root=1;
            if (e[4]==0xef) { at=le(e+8,4); count=le(e+12,4); }
        }
        CHECK(root,"MacRemoteScreen is not on this drive.");
        load_esp(&part[0],esp);
        putle((byte *)(uintptr_t)part[0].data+28,4,at);
    }
    CHECK(at && at+count<=capacity,"MacRemoteScreen is not on this drive.");
    if (!part[0].data) find_looks(looks);
    CHECK(count==part[0].count,"The startup files on this drive have another size. Undo the install and install again.");
    static byte have[sizeof(buf)];
    work_total=count;
    for (lba off=0;off<count;) {
        lba chunk=count-off;
        if (chunk>sizeof(buf)/BS) chunk=sizeof(buf)/BS;
        fetch_part(&part[0],off,buf,chunk);
        fetch(dst,at+off,have,chunk*BS);
        if (memcmp(buf,have,chunk*BS)) store(at+off,buf,chunk*BS);
        off+=chunk;
        progress(chunk,"Updating the startup files");
    }
    flush_disk();
}

int main(int argc,char **argv) {
    setvbuf(stdout,NULL,_IONBF,0);
    signal(SIGPIPE,SIG_IGN);        /* finish even if the screen that started us goes away */
    const char *verb=argc>1?argv[1]:"";
    int install=!strcmp(verb,"install"), undoing=!strcmp(verb,"undo"), writing=install||undoing;
#ifdef MRS_TEST
    int boot=!strcmp(verb,"bootfiles");
    CHECK(argc==4 && (writing || boot || !strcmp(verb,"plan")),"plan|install|undo|bootfiles source target");
    src=open(argv[2],writing?O_RDWR:O_RDONLY);
    dst=open(argv[3],writing||boot?O_RDWR:O_RDONLY);
    source_map(stick=geometry(src));
    if (getenv("MRS_ROOT")) booted=atoi(getenv("MRS_ROOT"));
    CHECK(booted && booted<np,"MRS_ROOT");
    if (boot) { capacity=geometry(dst); bootfiles(ESP_IMAGE,getenv("MRS_LOOKS")); puts("done"); return 0; }
#else
    if (argc==2 && !strcmp(verb,"disks")) { list_disks(); return 0; }
    if (argc==2 && !strcmp(verb,"sticks")) { find_wedge("sd",ROOT_NAME,"stick"); return 0; }
    if (argc==5 && !strcmp(verb,"bootfiles")) {
        CHECK(!strncmp(argv[2],"wd",2) && !strncmp(argv[3],"sd",2),"wd0 sd0 image");
        src=open_disk(argv[3],O_RDONLY);
        source_map(stick=geometry(src));
        dst=open_disk(argv[2],O_RDWR);
        capacity=geometry(dst);
        /* Next to the EFI image, which is on the stick when it is plugged into a running system. */
        char looks[256];
        const char *slash=strrchr(argv[4],'/');
        snprintf(looks,sizeof(looks),"%.*s/bootpicker",slash?(int)(slash-argv[4]):1,slash?argv[4]:".");
        bootfiles(argv[4],looks);
        puts("done");
        return 0;
    }
    CHECK(argc==3 && (writing || !strcmp(verb,"plan")),"usage: mrs-install disks | plan wd0 | install wd0 | undo wd0");
    CHECK(!strncmp(argv[2],"wd",2) && argv[2][2] && !argv[2][2+strspn(argv[2]+2,"0123456789")],"not an internal drive");
    target=argv[2];
    check_mounts();
    open_usb(writing?O_RDWR:O_RDONLY);
    dst=open_disk(argv[2],writing?O_RDWR:O_RDONLY);
#endif
    capacity=geometry(dst);
    CHECK(capacity>4096 && capacity<UINT32_MAX,"This drive's size is not supported.");
    if (undoing) { undo(); puts("done"); return 0; }
    if (!ppc) {
        /* A protective entry in the first slot means GPT; plan_gpt() and plan_mbr() refuse hybrids. */
        fetch(dst,0,buf,BS);
        mbr=buf[450]!=0xee;
    }
    printf("map %s\n",ppc?"Apple":mbr?"MBR":"GPT");
    if (find_backup()) puts("undo");
#ifndef MRS_TEST
    if (install) hold_root();
#endif
    if (ppc) plan_apm(); else if (mbr) plan_mbr(); else plan_gpt();
    for (unsigned i=0;i<np;i++)
        printf("add %"PRIu64" %"PRIu64" %s\n",part[i].to,part[i].count,part[i].name);
    plan_backup();
    printf("backup %"PRIu64"\n",record_size());
    if (!install) return 0;
#ifdef MRS_TEST
    if (!ppc && !part[0].data) find_looks(getenv("MRS_LOOKS"));
#else
    if (!ppc && !part[0].data) find_looks(LOOKS);
#endif
    work_total=record_size()-HDR_SECTORS;
    for (unsigned i=0;i<np;i++) work_total+=part[i].count;
    unchanged();
    save_backup();
    commit();
    puts("done");
    return 0;
}
