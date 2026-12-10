#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(void) {
    size_t n = 0, cap = 16;
    char *s = malloc(cap);
    for (int i = 0; i < 2000000; i++) {
        char buf[16];
        int k = sprintf(buf, "%d,", i % 100);
        if (n + k > cap) { while (n + k > cap) cap *= 2; s = realloc(s, cap); }
        memcpy(s + n, buf, k);
        n += k;
    }
    printf("%zu\n", n);
    free(s);
    return 0;
}
