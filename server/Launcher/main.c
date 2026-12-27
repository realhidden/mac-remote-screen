#include <dlfcn.h>
#include <stdio.h>

typedef int (*mrs_server_run_fn)(int argc, char **argv);

int main(int argc, char **argv) {
    if (argc < 2) {
        fputs("usage: MacRemoteScreenServerHost PAYLOAD_DYLIB [ARGS...]\n", stderr);
        return 2;
    }

    void *payload = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (payload == NULL) {
        fprintf(stderr, "MacRemoteScreen host: dlopen failed: %s\n", dlerror());
        return 1;
    }

    mrs_server_run_fn run = (mrs_server_run_fn)dlsym(payload, "mrs_server_run");
    if (run == NULL) {
        fprintf(stderr, "MacRemoteScreen host: missing mrs_server_run: %s\n", dlerror());
        return 1;
    }

    return run(argc - 1, argv + 1);
}
