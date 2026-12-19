#include <stdint.h>
#include <stdio.h>
#include <windows.h>

int main(void) {
    int64_t n = 20000000;
    LARGE_INTEGER freq, t0, t1;
    QueryPerformanceFrequency(&freq);
    QueryPerformanceCounter(&t0);

    int64_t c1 = 0;
    for (int64_t i = 0; i < n; i++) {
        if ((i & 1) == 0) {
            c1 = c1 + 1;
        }
    }

    int64_t h = 0;
    for (int64_t i = 0; i < n; i++) {
        h = h ^ (i + 7);
    }

    int64_t w = 0;
    int64_t j = 0;
    while (j < n) {
        w = w + (j & 3);
        j = j + 1;
    }

    int64_t ns = 0;
    for (int64_t a = 0; a < 4500; a++) {
        for (int64_t b = 0; b < 4500; b++) {
            ns = ns + ((a ^ b) & 1);
        }
    }

    QueryPerformanceCounter(&t1);
    double ms = (double)(t1.QuadPart - t0.QuadPart) * 1000.0 / (double)freq.QuadPart;
    printf("%lld %lld %lld %lld | %.4f ms\n", (long long)c1, (long long)h, (long long)w, (long long)ns, ms);
    return 0;
}
