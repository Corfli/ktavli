#include <stdio.h>
int main(void) {
    unsigned h = 7;  /* unsigned: wraps like Corfli's int */
    for (int i = 0; i < 300000000; i++) {
        h = h * 31 + i;
        h = h ^ (h << 3);
    }
    printf("%d\n", (int)h);
    return 0;
}
