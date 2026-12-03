/* The handle under which a program's or shared library's static
 * destructors are registered with __cxa_atexit (C++ needs it; a
 * compiler's crtbegin.o would bring it). Hidden: each object has its own. */
__attribute__((visibility("hidden"))) void *__dso_handle = &__dso_handle;
