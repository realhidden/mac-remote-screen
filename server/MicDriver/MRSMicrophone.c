/* "MRS Microphone": the screen's microphone as an input of this Mac (an AudioServerPlugIn).
 *
 * Two devices on one clock. "MRS Microphone" is what apps record from. "MRS Microphone Feed" is
 * hidden (found by its UID only) and is what the app plays the screen's sound into: a sample
 * played for time t is what the microphone returns for time t. Anything never played is silence.
 * 48 kHz, mono, float. The app captures from the screen only while the microphone is running. */
#include <CoreAudio/AudioServerPlugIn.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <stdatomic.h>

#define EXPORT __attribute__((visibility("default")))
enum { PLUGIN = kAudioObjectPlugInObject, MIC = 2, MIC_STREAM, FEED, FEED_STREAM };
#define RATE 48000.0
#define PERIOD 12000            /* frames between zero timestamps */
#define RING 65536              /* 1.4 s, a power of two */

static AudioServerPlugInHostRef host;
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static UInt32 running[2];       /* StartIO calls outstanding: microphone, feed */
static UInt64 anchor;           /* host time of sample 0 */
static double ticks;            /* host ticks per frame */
static Float32 ring[RING];
static _Atomic SInt64 stamp[RING];      /* sample time + 1 of what is in ring[], 0 = nothing */

static UInt32 *runs(AudioObjectID dev) { return &running[dev == FEED]; }

/* ---- properties ---- */
static const AudioStreamBasicDescription format = {
    RATE, kAudioFormatLinearPCM, kAudioFormatFlagIsFloat | kAudioFormatFlagsNativeEndian | kAudioFormatFlagIsPacked,
    4, 1, 4, 1, 32, 0 };

#define ONE(type, v) do { if (data) { if (max < sizeof(type)) return kAudioHardwareBadPropertySizeError; \
    *(type *)data = (v); } *used = sizeof(type); return 0; } while (0)
/* As much of the list as fits. */
#define LIST(type, n, ...) do { const type l_[] = { __VA_ARGS__ }; UInt32 n_ = (n); \
    if (data && n_ > max / sizeof(type)) n_ = max / sizeof(type); \
    if (data) memcpy(data, l_, n_ * sizeof(type)); *used = n_ * sizeof(type); return 0; } while (0)
#define STR(s) ONE(CFStringRef, CFSTR(s))

static AudioObjectID by_uid(UInt32 qsize, const void *q) {
    CFStringRef uid = qsize == sizeof(uid) && q ? *(const CFStringRef *)q : NULL;
    if (uid && CFEqual(uid, CFSTR("MRSMicrophone"))) return MIC;
    if (uid && CFEqual(uid, CFSTR("MRSMicrophoneFeed"))) return FEED;
    return kAudioObjectUnknown;
}

/* With data == NULL only the size. CFStrings are constants, so handing out a reference is free. */
static OSStatus get(AudioObjectID o, const AudioObjectPropertyAddress *a, UInt32 qsize, const void *q,
                    UInt32 max, UInt32 *used, void *data) {
    bool in = a->mScope == kAudioObjectPropertyScopeInput, out = a->mScope == kAudioObjectPropertyScopeOutput;
    *used = 0;
    if (o == PLUGIN) switch (a->mSelector) {
    case kAudioObjectPropertyBaseClass: ONE(AudioClassID, kAudioObjectClassID);
    case kAudioObjectPropertyClass: ONE(AudioClassID, kAudioPlugInClassID);
    case kAudioObjectPropertyOwner: ONE(AudioObjectID, kAudioObjectUnknown);
    case kAudioObjectPropertyManufacturer: STR("MacRemoteScreen");
    case kAudioObjectPropertyOwnedObjects:
    case kAudioPlugInPropertyDeviceList: LIST(AudioObjectID, 2, MIC, FEED);
    case kAudioPlugInPropertyTranslateUIDToDevice: ONE(AudioObjectID, by_uid(qsize, q));
    case kAudioPlugInPropertyBoxList: LIST(AudioObjectID, 0, 0);
    case kAudioPlugInPropertyTranslateUIDToBox: ONE(AudioObjectID, kAudioObjectUnknown);
    case kAudioPlugInPropertyResourceBundle: STR("");
    default: return kAudioHardwareUnknownPropertyError;
    }
    bool mic = o == MIC || o == MIC_STREAM;
    if (o == MIC || o == FEED) {
        bool here = !(mic ? out : in);         /* its stream is in the scope asked for */
        switch (a->mSelector) {
        case kAudioObjectPropertyBaseClass: ONE(AudioClassID, kAudioObjectClassID);
        case kAudioObjectPropertyClass: ONE(AudioClassID, kAudioDeviceClassID);
        case kAudioObjectPropertyOwner: ONE(AudioObjectID, PLUGIN);
        case kAudioObjectPropertyName: if (mic) STR("MRS Microphone"); STR("MRS Microphone Feed");
        case kAudioObjectPropertyManufacturer: STR("MacRemoteScreen");
        case kAudioDevicePropertyDeviceUID: if (mic) STR("MRSMicrophone"); STR("MRSMicrophoneFeed");
        case kAudioDevicePropertyModelUID: STR("MRSMicrophoneModel");
        case kAudioDevicePropertyTransportType: ONE(UInt32, kAudioDeviceTransportTypeVirtual);
        case kAudioDevicePropertyRelatedDevices: LIST(AudioObjectID, 1, o);
        case kAudioDevicePropertyClockDomain: ONE(UInt32, 0);
        case kAudioDevicePropertyDeviceIsAlive: ONE(UInt32, 1);
        case kAudioDevicePropertyDeviceIsRunning: ONE(UInt32, __atomic_load_n(runs(o), __ATOMIC_RELAXED) != 0);
        case kAudioDevicePropertyDeviceCanBeDefaultDevice: ONE(UInt32, mic && in);
        case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice: ONE(UInt32, 0);
        case kAudioDevicePropertyLatency: ONE(UInt32, 0);
        case kAudioDevicePropertySafetyOffset: ONE(UInt32, 0);
        case kAudioObjectPropertyOwnedObjects:
        case kAudioDevicePropertyStreams: LIST(AudioObjectID, here ? 1 : 0, o + 1);
        case kAudioObjectPropertyControlList: LIST(AudioObjectID, 0, 0);
        case kAudioDevicePropertyNominalSampleRate: ONE(Float64, RATE);
        case kAudioDevicePropertyAvailableNominalSampleRates: LIST(AudioValueRange, 1, { RATE, RATE });
        case kAudioDevicePropertyIsHidden: ONE(UInt32, !mic);
        case kAudioDevicePropertyPreferredChannelsForStereo: LIST(UInt32, 2, 1, 1);
        case kAudioDevicePropertyZeroTimeStampPeriod: ONE(UInt32, PERIOD);
        default: return kAudioHardwareUnknownPropertyError;
        }
    }
    if (o == MIC_STREAM || o == FEED_STREAM) switch (a->mSelector) {
    case kAudioObjectPropertyBaseClass: ONE(AudioClassID, kAudioObjectClassID);
    case kAudioObjectPropertyClass: ONE(AudioClassID, kAudioStreamClassID);
    case kAudioObjectPropertyOwner: ONE(AudioObjectID, o - 1);
    case kAudioObjectPropertyOwnedObjects: LIST(AudioObjectID, 0, 0);
    case kAudioStreamPropertyIsActive: ONE(UInt32, 1);
    case kAudioStreamPropertyDirection: ONE(UInt32, mic);
    case kAudioStreamPropertyTerminalType:
        ONE(UInt32, mic ? kAudioStreamTerminalTypeMicrophone : kAudioStreamTerminalTypeLine);
    case kAudioStreamPropertyStartingChannel: ONE(UInt32, 1);
    case kAudioStreamPropertyLatency: ONE(UInt32, 0);
    case kAudioStreamPropertyVirtualFormat:
    case kAudioStreamPropertyPhysicalFormat: ONE(AudioStreamBasicDescription, format);
    case kAudioStreamPropertyAvailableVirtualFormats:
    case kAudioStreamPropertyAvailablePhysicalFormats:
        LIST(AudioStreamRangedDescription, 1, { format, { RATE, RATE } });
    default: return kAudioHardwareUnknownPropertyError;
    }
    return kAudioHardwareBadObjectError;
}

static Boolean has(AudioServerPlugInDriverRef d, AudioObjectID o, pid_t pid, const AudioObjectPropertyAddress *a) {
    UInt32 n;
    (void)d; (void)pid;
    return a && get(o, a, 0, NULL, 0, &n, NULL) == 0;
}
static OSStatus settable(AudioServerPlugInDriverRef d, AudioObjectID o, pid_t pid, const AudioObjectPropertyAddress *a,
                         Boolean *yes) {
    UInt32 n;
    (void)d; (void)pid;
    if (!a || !yes) return kAudioHardwareIllegalOperationError;
    *yes = false;
    return get(o, a, 0, NULL, 0, &n, NULL);
}
static OSStatus get_size(AudioServerPlugInDriverRef d, AudioObjectID o, pid_t pid, const AudioObjectPropertyAddress *a,
                         UInt32 qsize, const void *q, UInt32 *size) {
    (void)d; (void)pid;
    return a && size ? get(o, a, qsize, q, 0, size, NULL) : kAudioHardwareIllegalOperationError;
}
static OSStatus get_data(AudioServerPlugInDriverRef d, AudioObjectID o, pid_t pid, const AudioObjectPropertyAddress *a,
                         UInt32 qsize, const void *q, UInt32 max, UInt32 *size, void *data) {
    (void)d; (void)pid;
    return a && size && data ? get(o, a, qsize, q, max, size, data) : kAudioHardwareIllegalOperationError;
}
/* Nothing can be changed; asking for the format there is, is fine. */
static OSStatus set_data(AudioServerPlugInDriverRef d, AudioObjectID o, pid_t pid, const AudioObjectPropertyAddress *a,
                         UInt32 qsize, const void *q, UInt32 size, const void *data) {
    AudioStreamRangedDescription now;
    UInt32 n;
    (void)d; (void)pid;
    if (!a || !data) return kAudioHardwareIllegalOperationError;
    OSStatus e = get(o, a, qsize, q, sizeof(now), &n, &now);
    if (e) return e;
    return n == size && !memcmp(&now, data, n) ? 0 : kAudioHardwareUnsupportedOperationError;
}

/* ---- sound ---- */
static OSStatus start(AudioServerPlugInDriverRef d, AudioObjectID dev, UInt32 client) {
    (void)d; (void)client;
    if (dev != MIC && dev != FEED) return kAudioHardwareBadObjectError;
    pthread_mutex_lock(&lock);
    if (!running[0] && !running[1]) __atomic_store_n(&anchor, mach_absolute_time(), __ATOMIC_RELEASE);
    if (!running[0] && !running[1]) for (int i = 0; i < RING; i++) atomic_store(&stamp[i], 0);
    ++*runs(dev);
    pthread_mutex_unlock(&lock);
    return 0;
}
static OSStatus stop(AudioServerPlugInDriverRef d, AudioObjectID dev, UInt32 client) {
    (void)d; (void)client;
    if (dev != MIC && dev != FEED) return kAudioHardwareBadObjectError;
    pthread_mutex_lock(&lock);
    if (*runs(dev)) --*runs(dev);
    pthread_mutex_unlock(&lock);
    return 0;
}
static OSStatus zero_time(AudioServerPlugInDriverRef d, AudioObjectID dev, UInt32 client, Float64 *sample,
                          UInt64 *time, UInt64 *seed) {
    (void)d; (void)client;
    if (dev != MIC && dev != FEED) return kAudioHardwareBadObjectError;
    UInt64 a = __atomic_load_n(&anchor, __ATOMIC_ACQUIRE), now = mach_absolute_time();
    UInt64 n = now > a ? (UInt64)((now - a) / (PERIOD * ticks)) : 0;
    *sample = (Float64)n * PERIOD;
    *time = a + (UInt64)(n * (PERIOD * ticks));
    *seed = 1;
    return 0;
}
static OSStatus will_do(AudioServerPlugInDriverRef d, AudioObjectID dev, UInt32 client, UInt32 op, Boolean *will,
                        Boolean *in_place) {
    (void)d; (void)client;
    *will = (dev == MIC && op == kAudioServerPlugInIOOperationReadInput) ||
            (dev == FEED && op == kAudioServerPlugInIOOperationWriteMix);
    *in_place = true;
    return 0;
}
static OSStatus io(AudioServerPlugInDriverRef d, AudioObjectID dev, AudioObjectID stream, UInt32 client, UInt32 op,
                   UInt32 frames, const AudioServerPlugInIOCycleInfo *c, void *main, void *second) {
    Float32 *b = main;
    (void)d; (void)stream; (void)client; (void)second;
    if (dev == MIC && op == kAudioServerPlugInIOOperationReadInput) {
        SInt64 t = (SInt64)c->mInputTime.mSampleTime;
        for (UInt32 i = 0; i < frames; i++, t++) {
            UInt32 at = (UInt64)t % RING;
            b[i] = atomic_load_explicit(&stamp[at], memory_order_acquire) == t + 1 ? ring[at] : 0;
        }
    } else if (dev == FEED && op == kAudioServerPlugInIOOperationWriteMix) {
        SInt64 t = (SInt64)c->mOutputTime.mSampleTime;
        for (UInt32 i = 0; i < frames; i++, t++) {
            UInt32 at = (UInt64)t % RING;
            ring[at] = b[i];
            atomic_store_explicit(&stamp[at], t + 1, memory_order_release);
        }
    }
    return 0;
}
static OSStatus cycle(AudioServerPlugInDriverRef d, AudioObjectID dev, UInt32 client, UInt32 op, UInt32 frames,
                      const AudioServerPlugInIOCycleInfo *c) {
    (void)d; (void)dev; (void)client; (void)op; (void)frames; (void)c;
    return 0;
}

/* ---- the plug-in ---- */
static OSStatus init(AudioServerPlugInDriverRef d, AudioServerPlugInHostRef h) {
    mach_timebase_info_data_t tb;
    (void)d;
    host = h;
    mach_timebase_info(&tb);
    ticks = 1e9 * tb.denom / tb.numer / RATE;
    return 0;
}
static OSStatus create(AudioServerPlugInDriverRef d, CFDictionaryRef x, const AudioServerPlugInClientInfo *c, AudioObjectID *o) {
    (void)d; (void)x; (void)c; (void)o;
    return kAudioHardwareUnsupportedOperationError;
}
static OSStatus destroy(AudioServerPlugInDriverRef d, AudioObjectID o) {
    (void)d; (void)o;
    return kAudioHardwareUnsupportedOperationError;
}
static OSStatus client_change(AudioServerPlugInDriverRef d, AudioObjectID o, const AudioServerPlugInClientInfo *c) {
    (void)d; (void)o; (void)c;
    return 0;
}
static OSStatus config_change(AudioServerPlugInDriverRef d, AudioObjectID o, UInt64 action, void *info) {
    (void)d; (void)o; (void)action; (void)info;
    return 0;
}
static HRESULT query(void *d, REFIID iid, LPVOID *out);
static ULONG ref(void *d) { (void)d; return 1; }        /* lives as long as the process */

static AudioServerPlugInDriverInterface vtable = {
    NULL, query, ref, ref, init, create, destroy, client_change, client_change, config_change, config_change,
    has, settable, get_size, get_data, set_data, start, stop, zero_time, will_do, cycle, io, cycle };
static AudioServerPlugInDriverInterface *driver = &vtable;

static HRESULT query(void *d, REFIID iid, LPVOID *out) {
    CFUUIDRef u = CFUUIDCreateFromUUIDBytes(NULL, iid);
    bool ok = CFEqual(u, IUnknownUUID) || CFEqual(u, kAudioServerPlugInDriverInterfaceUUID);
    (void)d;
    CFRelease(u);
    *out = ok ? &driver : NULL;
    return ok ? 0 : E_NOINTERFACE;
}
EXPORT void *MRSMicrophoneCreate(CFAllocatorRef a, CFUUIDRef type) {
    (void)a;
    return CFEqual(type, kAudioServerPlugInTypeUUID) ? &driver : NULL;
}
