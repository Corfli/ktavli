#include <stdio.h>
#include <stdlib.h>
static int cmp(const void *a, const void *b) { int x = *(const int *)a, y = *(const int *)b; return (x > y) - (x < y); }
int main(void) {
    int n = 2000000, *xs = malloc(n * sizeof(int));
    long long seed = 12345;
    for (int i = 0; i < n; i++) { seed = (seed * 1103515245 + 12345) % 2147483648; xs[i] = seed % 1000000; }
    qsort(xs, n, sizeof(int), cmp);
    printf("%d %d %d\n", xs[0], xs[1000000], xs[1999999]);
    free(xs);
    return 0;
}
