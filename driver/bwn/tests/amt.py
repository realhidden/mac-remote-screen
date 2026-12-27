#!/usr/bin/env python3
"""Run actual MAC-filter implementation against the rev40 AMT object layout."""
from pathlib import Path
import subprocess
import tempfile
root=Path(__file__).resolve().parents[1]
s=(root/"b43/b43_main_glue.c").read_text()
def function(head):
    start=s.index(head)
    return s[start:s.index("\n}\n",start)+3]
body=function("static void b43_amt_write(")+function("void b43_macfilter_set(")
code=r'''
#include <assert.h>
#include <stdint.h>
#include <string.h>
#include <stdio.h>
typedef uint8_t u8;typedef uint16_t u16;typedef uint32_t u32;
#define ETH_ALEN 6
#define B43_SHM_RCMTA 4
#define B43_MACFILTER_SELF 0
#define B43_MACFILTER_BSSID 3
#define B43_MMIO_MACFILTER_CONTROL 0x420
#define B43_MMIO_MACFILTER_DATA 0x422
#define NL80211_IFTYPE_AP 3
struct dd {int core_rev;};struct wl {int if_type;};
struct b43_wldev {struct dd *dev;struct wl *wl;};
static u32 object[128];static unsigned writes,legacy;
static u16 old_control,old_mac[3];
static u32 b43_shm_read32(struct b43_wldev*d,u16 route,u16 off){
 (void)d;assert(route==4 && off<128);return object[off];
}
static void b43_shm_write32(struct b43_wldev*d,u16 route,u16 off,u32 val){
 (void)d;assert(route==4 && off<128);object[off]=val;writes++;
}
static void b43_write16(struct b43_wldev*d,u16 off,u16 val){
 (void)d;if(off==0x420)old_control=val;else{assert(off==0x422);old_mac[legacy++]=val;}
}
'''+body+r'''
int main(void){
 struct dd dd={42};struct wl wl={0};struct b43_wldev d={&dd,&wl};
 const u8 mac[6]={0x08,0x6d,0x41,0xdc,0x85,0x3e};
 const u8 bssid[6]={0x64,0xa5,0xc3,0x64,0x8e,0x3e};
 object[127]=0x00401234;
 b43_macfilter_set(&d,0,mac);
 assert(object[126]==0xdc416d08 && object[127]==0x80483e85 && writes==2 && !legacy);
 b43_macfilter_set(&d,3,bssid);
 assert(object[124]==0x64c3a564 && object[125]==0x80023e8e && writes==4);
 b43_macfilter_set(&d,3,NULL);
 assert(!object[124] && !object[125] && writes==6);
 wl.if_type=3;b43_macfilter_set(&d,3,bssid);assert(object[125]==0x80063e8e);
 b43_macfilter_set(&d,0,NULL);assert(!object[126] && !object[127]);
 dd.core_rev=16;b43_macfilter_set(&d,0,mac);
 assert(old_control==0x20 && legacy==3 && old_mac[0]==0x6d08 && old_mac[1]==0xdc41 && old_mac[2]==0x3e85);
 puts("AMT: rev40 SELF/BSSID slots, attributes, clear, object units and legacy path passed");
}
'''
with tempfile.TemporaryDirectory(prefix="bwn-amt-") as temp:
 c,binary=Path(temp)/"test.c",Path(temp)/"test"
 c.write_text(code)
 subprocess.run(["cc","-std=c99","-Wall","-Wextra","-Werror","-fsanitize=undefined","-fno-sanitize-recover=all",str(c),"-o",str(binary)],check=True)
 subprocess.run([str(binary)],check=True)
