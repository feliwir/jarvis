/* What the check's library offers the program. */
#ifndef CHECK_H
#define CHECK_H

/* Set by the library's constructor, before the program's main. */
extern int check_ready;

/* Adds to this thread's count in the library and returns it. */
int check_count(int add);

#endif
