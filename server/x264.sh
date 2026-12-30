#!/bin/bash
# libx264, static, for the screens with a slow CPU (Sources/CX264), into server/.x264. Built once per
# version. x264 is GPL 2 or later: an app built with it may only be passed on under the GPL.
# Without it the package builds as well and every screen gets VideoToolbox's stream.
set -euo pipefail
cd "$(dirname "$0")"
COMMIT=b35605ace3ddf7c1a5d67a2eb553f034aef41d55 # stable, 0.165.3222
BUILT="$COMMIT group between500"
[ "$(cat .x264/commit 2>/dev/null)" = "$BUILT" ] && exit 0
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
git init -q "$T"
git -C "$T" fetch -q --depth 1 https://code.videolan.org/videolan/x264.git "$COMMIT"
git -C "$T" checkout -q FETCH_HEAD
# Its threads join the encoder's work interval (mrs_x264_join in x264enc.c).
python3 -I - "$T/common/threadpool.c" <<'PY'
import sys
s = open(sys.argv[1]).read()
for a, b in (
    ("struct x264_threadpool_t\n{\n", "void *mrs_x264_join( void *group );\nvoid mrs_x264_leave( void *group, void *token );\n"
     "extern void *mrs_x264_group;\n\nstruct x264_threadpool_t\n{\n    void           *group;\n"),
    ("    while( !pool->exit )\n    {\n        x264_threadpool_job_t *job", "    void *token = mrs_x264_join( pool->group );\n"
     "    while( !pool->exit )\n    {\n        x264_threadpool_job_t *job"),
    ("        x264_sync_frame_list_push( &pool->done, (void*)job );\n    }\n    return NULL;\n",
     "        x264_sync_frame_list_push( &pool->done, (void*)job );\n    }\n    mrs_x264_leave( pool->group, token );\n    return NULL;\n"),
    ("    pool->threads   = threads;\n", "    pool->threads   = threads;\n    pool->group     = mrs_x264_group;\n"),
):
    assert s.count(a) == 1, a
    s = s.replace(a, b)
open(sys.argv[1], "w").write(s)
PY
# Motion vectors between pixels cost a slow CPU up to three filter passes, so they have to be worth it:
# film took an iMac G4 8-9% less time for 1.4% more data and the same quality (SSIM 0.9917, 0.9916).
# That was a weight of 90; 500 takes an iMac G3 another 4% off for 3% more data.
python3 -I - "$T/encoder/me.c" <<'PY'
import sys
s = open(sys.argv[1]).read()
for a, b in (
    ("#define COST_MV_SAD( mx, my ) \\\n", """/* by quarter pixels, down and across: none, one direction, both, by way of the middle */
static ALWAYS_INLINE int mrs_between( x264_t *h, int mx, int my )
{
    static const uint8_t w[16] = { 0,2,2,2, 2,3,4,3, 2,4,4,4, 2,3,4,3 };
    return w[(my&3)*4+(mx&3)] * 500 * h->mb.i_qp / 26 >> 1;
}

#define COST_MV_SAD( mx, my ) \\
"""),
    ("             + p_cost_mvx[ mx ] + p_cost_mvy[ my ]; \\\n    if( b_chroma_me && cost < bcost ) \\\n",
     "             + p_cost_mvx[ mx ] + p_cost_mvy[ my ] + mrs_between( h, mx, my ); \\\n    if( b_chroma_me && cost < bcost ) \\\n"),
):
    assert s.count(a) == 1, a
    s = s.replace(a, b)
open(sys.argv[1], "w").write(s)
PY
export MACOSX_DEPLOYMENT_TARGET=14.0
P=$PWD/.x264; rm -rf "$P"
(cd "$T" && ./configure --prefix="$P" --enable-static --disable-cli --disable-opencl --bit-depth=8 --chroma-format=420 \
    && make -j"$(sysctl -n hw.ncpu)" && make install-lib-static) >"$T/log" 2>&1 || { tail -20 "$T/log"; exit 1; }
echo "$BUILT" > .x264/commit
