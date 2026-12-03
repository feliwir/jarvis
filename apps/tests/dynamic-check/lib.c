/*
 * The check's library: the program needs it (DT_NEEDED), so the dynamic
 * linker loads it before the program starts, runs its constructor, and
 * gives each thread its own copy of its thread-local.
 */
#include "check.h"

int check_ready;
static __thread int count;

__attribute__((constructor)) static void ready(void) { check_ready = 42; }

int check_count(int add)
{
	count += add;
	return count;
}
