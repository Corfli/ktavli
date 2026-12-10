#include <stdio.h>
#include <stdlib.h>
typedef struct { double x, y, vx, vy; } P;
int main(void) {
    int n = 0, cap = 0;
    P *ps = NULL;
    for (int i = 0; i < 100000; i++) {
        if (n == cap) { cap = cap ? cap * 2 : 16; ps = realloc(ps, cap * sizeof(P)); }
        ps[n++] = (P){ (double)(i % 100), (double)(i % 37), 1.0 + (double)(i % 7) * 0.5, -0.5 + (double)(i % 11) * 0.1 };
    }
    for (int step = 0; step < 100; step++)
        for (int k = 0; k < n; k++) {
            ps[k].x += ps[k].vx * 0.01;
            ps[k].y += ps[k].vy * 0.01;
            if (ps[k].x > 100.0) ps[k].vx = -ps[k].vx;
            if (ps[k].y < 0.0) ps[k].vy = -ps[k].vy;
        }
    double sx = 0, sy = 0;
    for (int k = 0; k < n; k++) { sx += ps[k].x; sy += ps[k].y; }
    printf("%.15g %.15g\n", sx, sy);
    free(ps);
    return 0;
}
