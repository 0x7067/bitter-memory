// Without this, search scores differ in their last digit between processors.
#pragma STDC FP_CONTRACT OFF
#include "sqlite3.c"

// SQLite exposes borrowed C strings and raw buffers across the Blood FFI boundary.
unsigned long long bm_sqlite_strlen(const void *s) {
    return (unsigned long long)strlen((const char *)s);
}

void *bm_sqlite_copy(void *to, const void *from, unsigned long long n) {
    return memcpy(to, from, (size_t)n);
}
