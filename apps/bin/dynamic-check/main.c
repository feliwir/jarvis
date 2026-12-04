/*
 * A test program for the boot checks, linked dynamically: the dynamic
 * linker loads the C library and the check's library, runs constructors,
 * makes each thread's thread-locals, and loads a plugin on request.
 *
 * Exits with 0 when everything did what it should, 1 otherwise, naming
 * what did not.
 */
#include <dlfcn.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>

#include "check.h"

static __thread int mine = 7;
static int failures;

static void expect(int ok, const char *what)
{
	if (!ok) {
		printf("dynamic-check: %s failed\n", what);
		failures++;
	}
}

static void *counting(void *arg)
{
	int step = (int)(long)arg;
	int last = 0;
	for (int i = 0; i < 1000; i++)
		last = check_count(step);
	mine += step;
	return (void *)(long)(last == 1000 * step && mine == 7 + step);
}

int main(int argc, char **argv)
{
	(void)argv;
	/* The process manager's, not the stack the dynamic linker saw. */
	expect(argc == 1 && getenv("PATH") != NULL, "the arguments and the environment");
	expect(check_ready == 42, "the library's constructor");

	pthread_t threads[2];
	for (long i = 0; i < 2; i++)
		pthread_create(&threads[i], NULL, counting, (void *)(i + 1));
	for (int i = 0; i < 2; i++) {
		void *ok = NULL;
		pthread_join(threads[i], &ok);
		expect(ok != NULL, "a thread's own thread-locals");
	}
	expect(check_count(0) == 0 && mine == 7, "the main thread's thread-locals");

	void *plugin = dlopen("libcheck-plugin.so", RTLD_NOW);
	expect(plugin != NULL, "dlopen");
	if (plugin) {
		const char *(*name)(void) = (const char *(*)(void))dlsym(plugin, "plugin_name");
		int (*calls)(void) = (int (*)(void))dlsym(plugin, "plugin_calls");
		expect(name && calls, "dlsym");
		if (name && calls) {
			expect(calls() == 1 && calls() == 2, "the plugin's thread-local");
			printf("dynamic-check: %s loaded\n", name());
		}
		expect(dlclose(plugin) == 0, "dlclose");
	}

	if (failures == 0)
		printf("dynamic-check: ok\n");
	return failures ? 1 : 0;
}
