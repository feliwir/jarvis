/* Panics abort on Jarvis, so nothing unwinds; backtraces come out empty. */
typedef unsigned long uintptr_t;
struct _Unwind_Context; struct _Unwind_Exception;
int _Unwind_Backtrace(void *trace, void *arg) { (void)trace; (void)arg; return 5; }
uintptr_t _Unwind_GetIP(struct _Unwind_Context *c) { (void)c; return 0; }
uintptr_t _Unwind_GetIPInfo(struct _Unwind_Context *c, int *before) { (void)c; *before = 0; return 0; }
uintptr_t _Unwind_GetCFA(struct _Unwind_Context *c) { (void)c; return 0; }
void _Unwind_SetGR(struct _Unwind_Context *c, int i, uintptr_t v) { (void)c; (void)i; (void)v; }
void _Unwind_SetIP(struct _Unwind_Context *c, uintptr_t v) { (void)c; (void)v; }
void *_Unwind_GetLanguageSpecificData(struct _Unwind_Context *c) { (void)c; return 0; }
uintptr_t _Unwind_GetRegionStart(struct _Unwind_Context *c) { (void)c; return 0; }
uintptr_t _Unwind_GetTextRelBase(struct _Unwind_Context *c) { (void)c; return 0; }
uintptr_t _Unwind_GetDataRelBase(struct _Unwind_Context *c) { (void)c; return 0; }
void *_Unwind_FindEnclosingFunction(void *pc) { (void)pc; return 0; }
int _Unwind_RaiseException(struct _Unwind_Exception *e) { (void)e; __builtin_trap(); }
void _Unwind_Resume(struct _Unwind_Exception *e) { (void)e; __builtin_trap(); }
void _Unwind_DeleteException(struct _Unwind_Exception *e) { (void)e; }
