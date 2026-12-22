#ifdef __wasm__
#include <stddef.h>
#define fprintf(...) ((void)0)
#define printf(...) ((void)0)
#define stderr 0
#define abort() __builtin_trap()
#define free(x) ((void)(x))
#define malloc(x) ((void*)0)
#else
#include <stdio.h>
#include <stdlib.h>
#endif
