#!/usr/bin/env python3
"""Run the actual revision-11 decoder against descriptor-position fixtures."""
from pathlib import Path
import subprocess
import tempfile
root = Path(__file__).resolve().parents[1]
source = (root / "b43/bwn_b43.c").read_text()
header = (root / "compat/linux/ssb/ssb.h").read_text()
structs = header[header.index("struct ssb_sprom_core_pwr_info {"):]
structs = structs[:structs.index("\n};", structs.index("struct ssb_sprom {")) + 3]
helper = source[source.index("static s8 sprom_extract_antgain"):source.index("static void bcma_sprom_extract_r8")]
code = r'''
#include <stdint.h>
#include <assert.h>
#include <string.h>
#include <stdio.h>
typedef uint8_t u8; typedef int8_t s8; typedef uint16_t u16; typedef uint32_t u32;
#define __aligned(x) __attribute__((aligned(x)))
#define SPOFF(x) ((x)/sizeof(u16))
#define SSB_SPROM1_SPID 4
''' + structs + "\nstruct bcma_bus { struct ssb_sprom sprom; };\n" + helper + r'''
int main(void) {
    u16 w[234]={0}; struct bcma_bus b={0};
    w[70]=1; w[71]=0x1234;
    w[72]=0x1234; w[73]=0x5678; w[74]=0x9abc;
    w[80]=0x0503; w[84]=0xa533; w[85]=0x1101; w[86]=0x101;
    w[113]=0xbbbc; w[133]=0xb3b3; w[153]=0xffff;
    w[65]=0x2205; w[66]=0x1001; w[67]=0x1040; w[68]=2;
    w[108]=0xab45; w[109]=0x1111; w[110]=0x2222; w[111]=0x3333;
    w[114]=0x6655; w[115]=0x8877;
    bcma_sprom_extract_r11(&b,w);
    const u8 mac[]={0x12,0x34,0x56,0x78,0x9a,0xbc};
    assert(!memcmp(b.sprom.il0mac,mac,6));
    assert(b.sprom.boardflags==0x10401001 && b.sprom.boardflags3==0x12340001);
    assert(b.sprom.board_rev==0x2205 && b.sprom.boardflags2==2);
    assert(b.sprom.ant_available_bg==3 && b.sprom.ant_available_a==5);
    assert(b.sprom.txchain==3 && b.sprom.rxchain==3 && b.sprom.antswitch==0xa5);
    assert(b.sprom.femctrl==2 && b.sprom.fem.ghz2.pdet_range==16);
    assert(b.sprom.fem.ghz2.tssipos==1 && b.sprom.fem.ghz2.extpa_gain==0);
    assert(b.sprom.rxcal2g[0]==0xbc && b.sprom.rxcal2g[1]==0xb3);
    assert(b.sprom.rxcal2g[2]==0xff && b.sprom.rxcal5gl[0]==0xbb);
    assert(b.sprom.core_pwr_info[0].maxpwr_2g==0x45);
    assert(b.sprom.core_pwr_info[0].pa_2g[2]==0x3333);
    assert(b.sprom.core_pwr_info[0].maxpwr_5gl==0x55);
    assert(b.sprom.core_pwr_info[0].maxpwr_5g==0x66);
    assert(b.sprom.core_pwr_info[0].maxpwr_5gh==0x77);
    assert(!b.sprom.fem.ghz2.tr_iso && !b.sprom.fem.ghz2.antswlut);
    puts("SROM11: MAC, board flags, chains, FEM and per-core calibration passed");
}
'''
with tempfile.TemporaryDirectory(prefix="bwn-sprom11-") as temp:
    c, binary = Path(temp)/"test.c", Path(temp)/"test"
    c.write_text(code)
    subprocess.run(["cc", "-std=c99", "-Wall", "-Wextra", "-Werror",
                    "-fsanitize=undefined", "-fno-sanitize-recover=all",
                    str(c), "-o", str(binary)], check=True)
    subprocess.run([str(binary)], check=True)
