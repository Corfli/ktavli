#include <stdio.h>
static int gcd(int a, int b) { int x = a, y = b; while (y != 0) { int t = x % y; x = y; y = t; } return x; }
int main(void) { long long t = 0; for (int i = 1; i <= 2000; i++) for (int j = 1; j <= 2000; j++) t += gcd(i, j); printf("%lld\n", t); return 0; }
