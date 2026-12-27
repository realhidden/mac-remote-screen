/* Loads the built driver the way coreaudiod does and checks what it answers. */
#include <CoreAudio/AudioServerPlugIn.h>
#include <mach/mach_time.h>
#include <math.h>
#include <stdio.h>
#include <unistd.h>
static int bad;
#define T(c, ...) do { if (!(c)) { bad++; printf("FAIL %d: ", __LINE__); printf(__VA_ARGS__); puts(""); } } while (0)
static AudioServerPlugInDriverRef D;
static UInt32 prop(AudioObjectID o, UInt32 sel, UInt32 scope, void *buf, UInt32 max) {
    AudioObjectPropertyAddress a = { sel, scope, 0 };
    UInt32 want = 0, got = 0;
    T((*D)->HasProperty(D, o, 0, &a), "object %u lacks %.4s", o, (char *)&sel);
    T(!(*D)->GetPropertyDataSize(D, o, 0, &a, 0, NULL, &want), "size of %.4s", (char *)&sel);
    T(!(*D)->GetPropertyData(D, o, 0, &a, 0, NULL, max, &got, buf), "data of %.4s", (char *)&sel);
    T(want == got, "%.4s: size %u, data %u", (char *)&sel, want, got);
    return got;
}
#define G kAudioObjectPropertyScopeGlobal
#define I kAudioObjectPropertyScopeInput
#define O kAudioObjectPropertyScopeOutput
static UInt32 u32(AudioObjectID o, UInt32 sel, UInt32 scope) { UInt32 v = 0xdead; prop(o, sel, scope, &v, 4); return v; }
static AudioObjectID uid(const char *s) {
    AudioObjectPropertyAddress a = { kAudioPlugInPropertyTranslateUIDToDevice, G, 0 };
    CFStringRef c = CFStringCreateWithCString(NULL, s, kCFStringEncodingUTF8);
    AudioObjectID id = 99; UInt32 n;
    (*D)->GetPropertyData(D, 1, 0, &a, sizeof(c), &c, 4, &n, &id);
    CFRelease(c);
    return id;
}
static void xfer(AudioObjectID dev, double t, Float32 *b, UInt32 n) {
    AudioServerPlugInIOCycleInfo c = { 0 };
    c.mInputTime.mSampleTime = c.mOutputTime.mSampleTime = t;
    (*D)->DoIOOperation(D, dev, dev + 1, 1, dev == 2 ? kAudioServerPlugInIOOperationReadInput : kAudioServerPlugInIOOperationWriteMix, n, &c, b, NULL);
}
int main(int argc, char **argv) {
    CFURLRef url = CFURLCreateFromFileSystemRepresentation(NULL, (const UInt8 *)argv[argc - 1], strlen(argv[argc - 1]), true);
    CFPlugInRef p = CFPlugInCreate(NULL, url);
    CFArrayRef f = p ? CFPlugInFindFactoriesForPlugInTypeInPlugIn(kAudioServerPlugInTypeUUID, p) : NULL;
    if (!f || CFArrayGetCount(f) != 1) { puts("FAIL: no factory in the bundle"); return 1; }
    IUnknownVTbl **u = CFPlugInInstanceCreate(NULL, CFArrayGetValueAtIndex(f, 0), kAudioServerPlugInTypeUUID);
    if (!u || (*u)->QueryInterface(u, CFUUIDGetUUIDBytes(kAudioServerPlugInDriverInterfaceUUID), (LPVOID *)&D)) { puts("FAIL: no interface"); return 1; }
    static const AudioServerPlugInHostInterface host;
    T(!(*D)->Initialize(D, &host), "init");

    AudioObjectID l[8];
    T(prop(1, kAudioPlugInPropertyDeviceList, G, l, sizeof l) == 8 && l[0] == 2 && l[1] == 4, "devices");
    T(prop(1, kAudioPlugInPropertyDeviceList, G, l, 8) == 8, "exact size");
    T(uid("MRSMicrophone") == 2 && uid("MRSMicrophoneFeed") == 4 && uid("x") == 0, "UIDs");
    T(!u32(2, kAudioDevicePropertyIsHidden, G) && u32(4, kAudioDevicePropertyIsHidden, G), "only the feed is hidden");
    T(u32(2, kAudioDevicePropertyDeviceCanBeDefaultDevice, I) == 1, "can be the default input");
    T(!u32(2, kAudioDevicePropertyDeviceCanBeDefaultDevice, O) && !u32(4, kAudioDevicePropertyDeviceCanBeDefaultDevice, O), "never an output");
    T(prop(2, kAudioDevicePropertyStreams, I, l, sizeof l) == 4 && l[0] == 3 && !prop(2, kAudioDevicePropertyStreams, O, l, sizeof l), "microphone stream");
    T(prop(4, kAudioDevicePropertyStreams, O, l, sizeof l) == 4 && l[0] == 5 && !prop(4, kAudioDevicePropertyStreams, I, l, sizeof l), "feed stream");
    T(u32(3, kAudioStreamPropertyDirection, G) == 1 && u32(5, kAudioStreamPropertyDirection, G) == 0, "directions");
    AudioStreamBasicDescription fm;
    prop(3, kAudioStreamPropertyVirtualFormat, G, &fm, sizeof fm);
    T(fm.mSampleRate == 48000 && fm.mChannelsPerFrame == 1 && fm.mBytesPerFrame == 4, "format");
    AudioObjectPropertyAddress a = { kAudioStreamPropertyVirtualFormat, G, 0 };
    T(!(*D)->SetPropertyData(D, 3, 0, &a, 0, NULL, sizeof fm, &fm), "same format");
    fm.mSampleRate = 44100;
    T((*D)->SetPropertyData(D, 3, 0, &a, 0, NULL, sizeof fm, &fm), "another format is refused");
    UInt32 dev[] = { kAudioObjectPropertyBaseClass, kAudioObjectPropertyClass, kAudioObjectPropertyOwner, kAudioObjectPropertyName,
        kAudioObjectPropertyManufacturer, kAudioDevicePropertyDeviceUID, kAudioDevicePropertyModelUID, kAudioDevicePropertyTransportType,
        kAudioDevicePropertyRelatedDevices, kAudioDevicePropertyClockDomain, kAudioDevicePropertyDeviceIsAlive, kAudioDevicePropertyLatency,
        kAudioDevicePropertySafetyOffset, kAudioObjectPropertyControlList, kAudioDevicePropertyNominalSampleRate,
        kAudioDevicePropertyAvailableNominalSampleRates, kAudioDevicePropertyPreferredChannelsForStereo, kAudioDevicePropertyZeroTimeStampPeriod };
    char big[256];
    for (unsigned d = 2; d <= 4; d += 2) for (unsigned i = 0; i < sizeof dev / 4; i++) prop(d, dev[i], G, big, sizeof big);
    a.mSelector = 'nope';
    T(!(*D)->HasProperty(D, 2, 0, &a) && !(*D)->HasProperty(D, 77, 0, &a), "unknown ones");

    /* What is played for a time is what is recorded for it; silence before, after and in gaps. */
    T(!u32(2, kAudioDevicePropertyDeviceIsRunning, G), "idle");
    (*D)->StartIO(D, 2, 1); (*D)->StartIO(D, 4, 1); (*D)->StartIO(D, 2, 2); (*D)->StopIO(D, 2, 2);
    T(u32(2, kAudioDevicePropertyDeviceIsRunning, G) == 1, "still one client");
    Float32 b[512], r[1536];
    for (int round = 0; round < 400; round++) {
        double t = 65000 + round * 1024.0;     /* over the ring's end, many times */
        for (int i = 0; i < 512; i++) b[i] = sinf(i + round);
        xfer(4, t, b, 512);
        xfer(2, t - 512, r, 1536);
        for (int i = 0; i < 512; i++) if (r[i] || r[512 + i] != sinf(i + round) || r[1024 + i]) { T(0, "round %d frame %d", round, i); break; }
    }
    /* The clock: 48000 frames a second, the same for both. */
    double s0, s1, s2; UInt64 h0, h1, h2, seed; mach_timebase_info_data_t tb; mach_timebase_info(&tb);
    (*D)->GetZeroTimeStamp(D, 2, 1, &s0, &h0, &seed); usleep(700000);
    (*D)->GetZeroTimeStamp(D, 2, 1, &s1, &h1, &seed); (*D)->GetZeroTimeStamp(D, 4, 1, &s2, &h2, &seed);
    double rate = (s1 - s0) / ((h1 - h0) * (double)tb.numer / tb.denom / 1e9);
    T(s1 > s0 && fabs(rate - 48000) < 1, "rate %.2f", rate);
    T(s1 == s2 && h1 == h2, "one clock");
    (*D)->StopIO(D, 2, 1); (*D)->StopIO(D, 4, 1);
    (*D)->StartIO(D, 2, 1); xfer(2, 65000 + 399 * 1024.0, r, 512);
    for (int i = 0; i < 512; i++) if (r[i]) { T(0, "old sound after a restart"); break; }
    puts(bad ? "FAILED" : "microphone driver: all checks passed");
    return bad != 0;
}
