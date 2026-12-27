#!/usr/bin/env python3
"""d11ac TX header MCL/series-control parity against wl's builder."""
from pathlib import Path
import subprocess
import tempfile
root=Path(__file__).resolve().parents[1]
s=(root/"b43/bwn_tx.c").read_text()
hdr=(root/"b43/bwn_b43.h").read_text()
common=(root/"b43/phy_common.h").read_text()
body=s[s.index("#define BWN_ACTXH_LEN"):s.index("\n}\n",s.index("bwn_generate_txhdr_ac(struct b43_wldev *dev"))+3]
rates="\n".join(line for line in hdr.splitlines() if line.startswith("#define BWN_RATE_"))+"\n"
start=common.index("#define B43_CHSPEC_BW_MASK")
chspec=common[start:common.index("\n}\n",common.index("b43_chspec_primary(u16 cs)"))+3]
code=r'''
#include <assert.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
typedef uint8_t u8;typedef uint16_t u16;typedef uint32_t u32;
#define B43_CCK_RATE_1MB 0x02
#define B43_CCK_RATE_2MB 0x04
#define B43_CCK_RATE_5MB 0x0B
#define B43_CCK_RATE_11MB 0x16
#define B43_OFDM_RATE_6MB 0x0C
#define B43_OFDM_RATE_9MB 0x12
#define B43_OFDM_RATE_12MB 0x18
#define B43_OFDM_RATE_18MB 0x24
#define B43_OFDM_RATE_24MB 0x30
#define B43_OFDM_RATE_36MB 0x48
#define B43_OFDM_RATE_48MB 0x60
#define B43_OFDM_RATE_54MB 0x6C
#define NL80211_BAND_2GHZ 1
#define NL80211_BAND_5GHZ 0
#define __arraycount(x) (sizeof(x)/sizeof((x)[0]))
typedef unsigned int u_int;
#define BWN_FCS_LEN 4
static int b43_is_cck_rate(int rate){return rate==2||rate==4||rate==0xB||rate==0x16;}
static int b43_is_ofdm_rate(int rate){return !b43_is_cck_rate(rate);}
static int band_now=NL80211_BAND_2GHZ;
static int b43_current_band(void *wl){(void)wl;return band_now;}
static u16 plcp_octets;static u8 plcp_rate;
static void b43_generate_plcp_hdr(void *p,u16 octets,u8 rate){
 (void)p;plcp_octets=octets;plcp_rate=rate;
}
struct phy{int channel;u16 chanspec;};struct dd{int core_rev;};
struct b43_wldev{struct phy phy;void *wl;struct dd *dev;};
static int bwn_mcl=-1;		/* hw.bwn.mcl */
static int bwn_series=-1;	/* hw.bwn.series */
static int bwn_frameid_wl=1;	/* hw.bwn.frameid */
'''+rates+chspec+body+r'''
static u16 rd16(const u8*h,int off){return h[off]|(h[off+1]<<8);}
 int main(void){
 (void)b43_chspec_primary;(void)bwn_hdr_probe;	/* extracted, not under test */
 /* wl TxFrameID layout: fifo bits 0-2, seq at bit 5, bits 3-4/15 clear */
 assert(bwn_txfid_seq_shift()==5);
 bwn_frameid_wl=0;
 assert(bwn_txfid_seq_shift()==3);	/* legacy (slot<<3)|fifo */
 bwn_frameid_wl=1;
 /* chanspec 0: the header falls back to channel | BW20 (| 5G band).
  * needprot=true, keyslot=-1 on every call below: an ERP-protected frame
  * (series bit2 CCK / bit3 OFDM), no hardware key. */
 struct dd dd={42};struct b43_wldev dev={.phy={.channel=13},.wl=NULL,.dev=&dd};
 u8 h[124];u8 frame[32];
 memset(frame,0,sizeof frame);
 frame[0]=0x08;frame[1]=0x00;			/* data frame */
 frame[22]=0x12;frame[23]=0x34;			/* seq */
 /* 1 Mbit/s unicast: wl MCL STMSDU|IACK|0x800; series nibble A, bit2
  * (CCK protection), NO bit4 (wl skips 1M), last */
 bwn_generate_txhdr_ac(&dev,h,frame,30,2,false,0x11,true,-1);
 assert(rd16(h,2)==0x4880);
 assert(rd16(h,4)==0x0002);			/* MCH FIX_RATE */
 assert(rd16(h,6)==0x100d);			/* chanspec 13 | BW20 */
 assert(rd16(h,10)==30+4);			/* FrameLen + FCS */
 assert(rd16(h,12)==0x0011);			/* TxFrameID */
 assert(rd16(h,14)==0x3412);			/* Seq from the frame */
 assert(rd16(h,0x24)==0x0A24);
 assert(plcp_octets==34 && plcp_rate==2);
 assert(rd16(h,0x14)==0x0044);			/* PHYCTL0 core0 non-sounding */
 assert(rd16(h,0x18)==0);			/* PHYCTL2 CCK index 0 */
 /* 1 Mbit/s no-ack (probe broadcast): drop IACK, keep 0x800 */
 bwn_generate_txhdr_ac(&dev,h,frame,30,2,true,0x19,true,-1);
 assert(rd16(h,2)==0x4800);
 assert(rd16(h,0x24)==0x0A24);
 /* 1 Mbit/s management frame (probe request fc 0x40): same word */
 frame[0]=0x40;
 bwn_generate_txhdr_ac(&dev,h,frame,30,2,true,0x19,true,-1);
 assert(rd16(h,0x24)==0x0A24);
 /* 2 Mbit/s unicast: bit4 joins (CCK != 1M), bit2 protection */
 frame[0]=0x08;
 bwn_generate_txhdr_ac(&dev,h,frame,30,4,false,0x21,true,-1);
 assert(rd16(h,2)==0x4880);
 assert(rd16(h,0x24)==0x0434);
 /* rate nibbles; CCK keeps bit4+bit2 */
 bwn_generate_txhdr_ac(&dev,h,frame,30,0xB,false,1,true,-1);
 assert(rd16(h,0x24)==0x0734);
 bwn_generate_txhdr_ac(&dev,h,frame,30,0x16,false,1,true,-1);
 assert(rd16(h,0x24)==0x0E34);
 bwn_generate_txhdr_ac(&dev,h,frame,30,0x16,true,1,true,-1);
 assert(rd16(h,0x24)==0x0E34);			/* noack same word */
 /* OFDM: bit0 + bit3 protection, NO bit4 (rate_info sign gate) */
 bwn_generate_txhdr_ac(&dev,h,frame,30,0xC,false,1,true,-1);
 assert(rd16(h,2)==0x4880 && rd16(h,0x24)==0x0B29);
 bwn_generate_txhdr_ac(&dev,h,frame,30,0x12,false,1,true,-1);
 assert(rd16(h,0x24)==0x0F29);
 bwn_generate_txhdr_ac(&dev,h,frame,30,0x24,false,1,true,-1);
 assert(rd16(h,0x24)==0x0E29);
 bwn_generate_txhdr_ac(&dev,h,frame,30,0x6C,false,1,true,-1);
 assert(rd16(h,0x24)==0x0C29);
 /* knobs: series=0 reproduces a zero series field (CCK keeps
  * the corrected bit4), series=8 forces bit3, mcl replaces wholesale */
 bwn_series=0;
 bwn_generate_txhdr_ac(&dev,h,frame,30,4,false,1,true,-1);
 assert(rd16(h,0x24)==0x0430);
 bwn_generate_txhdr_ac(&dev,h,frame,30,0xC,false,1,true,-1);
 assert(rd16(h,0x24)==0x0B21);
 bwn_series=8;
 bwn_generate_txhdr_ac(&dev,h,frame,30,4,false,1,true,-1);
 assert(rd16(h,0x24)==0x0438);
 bwn_series=-1;
 bwn_mcl=0x4080;
 bwn_generate_txhdr_ac(&dev,h,frame,30,4,false,1,true,-1);
 assert(rd16(h,2)==0x4080 && rd16(h,0x24)==0x0434);
 bwn_mcl=-1;
 /* 5 GHz sets the band bit of the chanspec; OFDM FT bit in PHYCTL0 */
 band_now=NL80211_BAND_5GHZ;dev.phy.channel=36;
 bwn_generate_txhdr_ac(&dev,h,frame,30,0xC,false,0x31,true,-1);
 assert(rd16(h,6)==(36|0x1000|0xC000));
 assert(rd16(h,0x14)&1);
 puts("TXH: wl-exact MCL 0x4880/0x4800 + series bit2/bit3/signed-bit4 passed");
}
'''
with tempfile.TemporaryDirectory(prefix="bwn-txhdr-") as temp:
 c,binary=Path(temp)/"test.c",Path(temp)/"test"
 c.write_text(code)
 subprocess.run(["cc","-std=c99","-Wall","-Wextra","-Werror","-fsanitize=undefined","-fno-sanitize-recover=all",str(c),"-o",str(binary)],check=True)
 subprocess.run([str(binary)],check=True)
