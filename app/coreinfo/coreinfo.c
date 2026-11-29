/*
 * kiln-coreinfo: prints the library_name and library_version of a libretro
 * core, one per line, as the core's retro_get_system_info gives them.
 *
 * Kiln is a static musl binary and cannot load a core, which links against
 * the firmware's glibc. This program does it in a process of its own, so a
 * core that crashes while it loads only ends this process. The libretro API
 * allows retro_get_system_info before retro_init, and this program calls
 * nothing else.
 *
 * usage: kiln-coreinfo <core.so>
 * Exit status: 0 on success, 1 when the core cannot be loaded or has no
 * retro_get_system_info, 2 on a wrong command line.
 */
#include <dlfcn.h>
#include <stdbool.h>
#include <stdio.h>
#include <unistd.h>

/* struct retro_system_info of libretro.h, which has kept this layout since
 * API version 1. */
struct retro_system_info {
    const char *library_name;
    const char *library_version;
    const char *valid_extensions;
    bool need_fullpath;
    bool block_extract;
};

int main(int argc, char **argv)
{
    if (argc != 2) {
        fprintf(stderr, "usage: %s <core.so>\n", argv[0]);
        return 2;
    }
    void *core = dlopen(argv[1], RTLD_LAZY | RTLD_LOCAL);
    if (!core) {
        fprintf(stderr, "%s\n", dlerror());
        return 1;
    }
    void (*get_info)(struct retro_system_info *) =
        (void (*)(struct retro_system_info *))dlsym(core, "retro_get_system_info");
    if (!get_info) {
        fprintf(stderr, "%s\n", dlerror());
        return 1;
    }
    struct retro_system_info info = {0};
    get_info(&info);
    printf("%s\n%s\n", info.library_name ? info.library_name : "",
           info.library_version ? info.library_version : "");
    fflush(stdout);
    /* _exit skips the core's destructors, which some cores crash in. */
    _exit(0);
}
