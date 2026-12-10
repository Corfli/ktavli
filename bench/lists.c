#include <stdio.h>
#include <stdlib.h>
int main(void) {
    int n = 0, cap = 0, *xs = NULL;
    for (int i = 0; i < 10000000; i++) {
        if (n == cap) { cap = cap ? cap * 2 : 16; xs = realloc(xs, cap * sizeof(int)); }
        xs[n++] = i % 1000;
    }
    long long total = 0;
    for (int r = 0; r < 20; r++)
        for (int i = 0; i < n; i++) total += xs[i];
    printf("%lld\n", total);
    free(xs);
    return 0;
}
