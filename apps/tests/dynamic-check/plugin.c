/*
 * A plugin for the check: loaded with dlopen while the program runs, with
 * a thread-local of its own (whose memory the dynamic linker makes only
 * when a thread first uses it).
 */
static __thread int calls;

int plugin_calls(void) { return ++calls; }
const char *plugin_name(void) { return "plugin"; }
