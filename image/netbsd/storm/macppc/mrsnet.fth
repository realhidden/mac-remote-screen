\ MRS NET 7. Loader and kernel over the network, into memory. The system itself is on the USB stick.
\ For Macs whose firmware does not start from USB (iMac G3). Writes nothing, neither disks nor NVRAM.
\ The Mac app hands it out (server/Sources/NetBoot), fills in both addresses and shows what to type:
\   boot enet:THE.MAC.APP'S.ADDRESS,mrsnet.fth,THIS.MAC'S.ADDRESS
\   mrs-net             or mrs-verbose, for all that the kernel has to say
\ On a line of its own: more than one word on the line with mrs-net stalled ofwboot in QEMU.
hex
dev /
new-device
" mrsnet" device-name
" block" encode-string " device_type" property

: server " @SERVER@" ;
: loader-path " enet:@SERVER@,ofwboot.xcf,@CLIENT@" ;
: kernel-path " enet:@SERVER@,netbsd-g3.gz,@CLIENT@" ;

0 value kernel-at
0 value kernel-len
0 value loader-at
0 value loader-len
0 value net-ih
0 value mem-ih
0 value mmu-ih
0 value scr-ih
0 value left
0 value top
0 value scale
0 value rect

: chosen-ih ( name len -- ihandle )
  " /chosen" find-package 0= if 2drop 0 exit then
  get-package-property if 0 exit then
  decode-int nip nip
;

\ The logo (bootpicker/logo.png): colour, x, y, width and height of each rectangle, back to front.
create rects
  00 c, 08 c, 01 c, 18 c, 01 c, 00 c, 07 c, 02 c, 1a c, 01 c, 00 c, 06 c,
  03 c, 1c c, 1e c, 00 c, 09 c, 21 c, 16 c, 05 c, 02 c, 0a c, 22 c, 14 c,
  02 c, 01 c, 07 c, 03 c, 19 c, 1c c, 03 c, 08 c, 1f c, 19 c, 01 c, 03 c,
  20 c, 04 c, 01 c, 1c c, 02 c, 09 c, 04 c, 17 c, 1b c, 00 c, 09 c, 07 c,
  16 c, 10 c, 00 c, 0a c, 05 c, 14 c, 14 c, 04 c, 0a c, 08 c, 14 c, 0e c,
  04 c, 0c c, 16 c, 10 c, 02 c, 02 c, 08 c, 05 c, 01 c, 1a c, 01 c, 09 c,
  02 c, 16 c, 01 c, 02 c, 0a c, 21 c, 14 c, 01 c, 03 c, 0a c, 24 c, 14 c,
  01 c, 00 c, 17 c, 0a c, 04 c, 04 c, 04 c, 0c c, 06 c, 07 c, 02 c, 04 c,
  15 c, 06 c, 07 c, 02 c, 06 c, 14 c, 1b c, 0a c, 01 c, 00 c, 11 c, 14 c,
  07 c, 01 c, 00 c, 14 c, 0b c, 01 c, 06 c, 05 c, 0a c, 1b c, 02 c, 02 c,
  00 c, 0f c, 0b c, 01 c, 03 c, 00 c, 1b c, 0b c, 04 c, 01 c, 04 c, 0b c,
  07 c, 09 c, 01 c, 00 c, 18 c, 0e c, 02 c, 01 c, 00 c, 12 c, 10 c, 03 c,
  01 c, 04 c, 0b c, 16 c, 12 c, 01 c, 06 c, 18 c, 1c c, 02 c, 01 c, 00 c,
  07 c, 03 c, 01 c, 01 c, 02 c, 1f c, 03 c, 01 c, 01 c, 02 c, 0a c, 05 c,
  01 c, 01 c, 02 c, 1d c, 05 c, 03 c, 01 c, 04 c, 14 c, 06 c, 08 c, 01 c,
  04 c, 1c c, 07 c, 01 c, 01 c, 00 c, 15 c, 08 c, 01 c, 01 c, 00 c, 16 c,
  09 c, 01 c, 01 c, 00 c, 0e c, 11 c, 01 c, 01 c, 00 c, 1a c, 11 c, 01 c,
  01 c, 00 c, 0f c, 12 c, 01 c, 01 c, 00 c, 19 c, 12 c, 01 c, 01 c, 00 c,
  10 c, 13 c, 01 c, 01 c, 05 c, 16 c, 13 c, 01 c, 01 c, 00 c, 18 c, 13 c,
  01 c, 01 c, 02 c, 0a c, 18 c, 01 c, 01 c, 02 c, 1d c, 18 c, 03 c, 01 c,
  01 c, 07 c, 1f c, 01 c, 01 c, 00 c, 00 c, 00 c,
create colours
  16 c, 14 c, 22 c,  ff c, f8 c, ee c,  e9 c, e1 c, d3 c,  b2 c, aa c, 9b c,
  9b c, e0 c, e8 c,  ff c, c4 c, 00 c,  54 c, 54 c, 64 c,  00 c, 00 c, 00 c,

: draw ( -- )
  " stdout" chosen-ih to scr-ih
  scr-ih 0= if exit then
  " depth" scr-ih ihandle>phandle get-package-property 0= if
    decode-int nip nip 8 <> if exit then
  then
  " dimensions" scr-ih $call-method ( width height )
  dup 96 / 1 max to scale
  scale 28 * scale 4 * + - to top
  scale 28 * - 2/ to left
  colours 20 7 " set-colors" scr-ih $call-method
  31 0 do
    rects i 5 * + to rect
    rect c@ 20 +
    rect 1 + c@ scale * left +
    rect 2 + c@ scale * top +
    rect 3 + c@ scale *
    rect 4 + c@ scale *
    " fill-rectangle" scr-ih $call-method
  loop
;
\ A screen that cannot draw, or not with a palette, does without.
: logo ( -- ) depth >r ['] draw catch drop depth r> - 0 max 0 ?do drop loop ;

: clear-page ( -- ) 0c emit logo cr cr ."    MacRemoteScreen" cr cr ;

: .kb ( bytes -- )
  3ff + 0a rshift
  base @ swap 0a base ! (.) type base !
  ."  KB" cr
;

\ Memory at a fixed place that the kernel, ofwboot (e00000) and load-base (800000) leave alone.
: claim-at ( addr size -- )
  2dup 0 " claim" mem-ih $call-method drop
  2dup 0 " claim" mmu-ih $call-method drop
  over swap -1 " map" mmu-ih $call-method
;

\ The network card's own load method: TFTP, straight to the address.
: fetch ( path len addr -- size )
  >r open-dev dup 0= if r> 2drop 0 exit then
  to net-ih
  r> " load" net-ih $call-method
  net-ih close-dev 0 to net-ih
;
: hang-up ( -- ) net-ih if net-ih 0 to net-ih close-dev then ;
: try-fetch ( path len addr -- size )
  ['] fetch catch if 3drop ['] hang-up catch drop 0 then
;

: no-answer ( -- )
  cr cr
  ."    No answer from the Mac app at " server type ." ." cr cr
  ."     - Is the network cable plugged in, at both ends?" cr
  ."     - Is the app open, with its network start switched on" cr
  ."       (Settings, Other Macs)?" cr cr
  ."    Then type mrs-net again." cr cr
;
: damaged ( -- )
  cr cr ."    That did not arrive in one piece. Type mrs-net again." cr cr
;

\ The kernel is one for G3 and G4. A G5 (970: 39, 970FX: 3c, 970MP: 44) hung while it loaded.
: g5? ( -- flag )
  " /cpus/@0" find-package 0= if false exit then
  " cpu-version" rot get-package-property if false exit then
  decode-int nip nip 10 rshift 39 45 between
;
: not-here ( -- )
  ."    This Mac has a G5 processor, and MacRemoteScreen runs only" cr
  ."    on a G3 or G4 so far. Nothing has changed on this Mac." cr cr
  ."    To start Mac OS, type mac-boot." cr cr
;

: mrs-get ( -- ok )
  kernel-len if true exit then
  kernel-at 0= if
    " memory" chosen-ih to mem-ih
    " mmu" chosen-ih to mmu-ih
    mem-ih 0= mmu-ih 0= or if
      ."    This Mac's firmware is too old or too new for this." cr false exit
    then
    1000000 500000 claim-at
    1000000 to loader-at
    1040000 to kernel-at
  then
  ."    1 of 2  Getting the loader ... "
  loader-path loader-at try-fetch to loader-len
  loader-len 0= if no-answer false exit then
  loader-at w@ 1df <> if damaged false exit then
  loader-len .kb
  ."    2 of 2  Getting the system, this takes longest ... "
  kernel-path kernel-at try-fetch
  dup 0= if no-answer exit then
  dup 4c0000 u> if drop damaged false exit then
  kernel-at w@ 1f8b <> if drop damaged false exit then
  dup .kb
  to kernel-len true
;

\ ofwboot opens "0,netbsd" for the kernel. Anything else is an empty disk to it.
0 instance value pos
0 instance value kernel?
: open ( -- ok )
  0 to pos
  my-args dup 6 < if 2drop false else
    + 6 - " netbsd" comp 0=
  then to kernel?
  true
;
: close ;
: seek ( lo hi -- status ) drop to pos 0 ;
: read ( addr len -- actual )
  kernel? 0= if tuck 0 fill exit then
  kernel-len pos - 0 max min
  dup if
    >r kernel-at pos + swap r@ move r>
    dup pos + to pos
  else nip then
;
: load ( addr -- size )
  loader-at swap loader-len move loader-len
;
: block-size 200 ;
: #blocks 8000 ;
: max-transfer 10000 ;
: dma-alloc alloc-mem ;
: dma-free free-mem ;
: mrs-ready ( -- ok )
  clear-page
  g5? if not-here false exit then
  mrs-get dup if
    cr ."    Starting. Leave the USB stick in: the rest comes from it." cr
  then
;
finish-device

dev /mrsnet
\ The kernel is quiet when it was started as "netbsd" from here (kernel/build.sh, mrs_quiet).
: mrs-net
  mrs-ready if " boot /mrsnet:0,ofwboot.xcf netbsd" evaluate then
;
: mrs-verbose
  mrs-ready if " boot /mrsnet:0,ofwboot.xcf verbose-netbsd" evaluate then
;
: hello
  clear-page
  g5? if not-here exit then
  ."    This Mac is about to become a second screen." cr
  ."    Nothing on its disk changes." cr cr
  ."     1. Plug in the USB stick that the app has written." cr
  ."     2. Leave the network cable in." cr
  ."     3. Type mrs-net and press Return." cr cr
;
hello
\ Straight to the prompt. The iMac's "boot", when the script came back to it, wiped the screen and
\ said "stack overflow".
\ (0: OpenBIOS has one item too few on its stack afterwards.)
0 quit
