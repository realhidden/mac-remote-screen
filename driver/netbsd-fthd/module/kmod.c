/* modload, modunload and a bit of modstat, without libprop: kmod load FILE | unload NAME | list */
#include <sys/param.h>
#include <sys/module.h>

#include <err.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int
main(int argc, char **argv)
{
	if (argc == 3 && strcmp(argv[1], "load") == 0) {
		modctl_load_t ml = { .ml_filename = argv[2] };

		if (modctl(MODCTL_LOAD, &ml) != 0)
			err(1, "%s", argv[2]);
	} else if (argc == 3 && strcmp(argv[1], "unload") == 0) {
		if (modctl(MODCTL_UNLOAD, argv[2]) != 0)
			err(1, "%s", argv[2]);
	} else if (argc == 2 && strcmp(argv[1], "list") == 0) {
		size_t size = 256 * 1024;
		int *n = malloc(size), i;
		struct iovec iov = { n, size };
		modstat_t *ms;

		if (n == NULL || modctl(MODCTL_STAT, &iov) != 0)
			err(1, "list");
		ms = (modstat_t *)(n + 1);
		for (i = 0; i < *n; i++)
			if (ms[i].ms_source == MODULE_SOURCE_FILESYS)
				printf("%s\n", ms[i].ms_name);
	} else
		errx(2, "usage: kmod load FILE | unload NAME | list");
	return 0;
}
