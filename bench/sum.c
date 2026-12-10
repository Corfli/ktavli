#include <stdio.h>
int main(void) { long long t = 0; for (int i = 0; i < 300000000; i++) t += i % 7; printf("%lld\n", t); return 0; }
