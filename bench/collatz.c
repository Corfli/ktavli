#include <stdio.h>
static int steps(long n) { long long x = n; int c = 0; while (x != 1) { if (x % 2 == 0) x = x / 2; else x = 3 * x + 1; c++; } return c; }
int main(void) { int best = 0; long long bn = 0; for (int i = 1; i < 2000000; i++) { int s = steps(i); if (s > best) { best = s; bn = i; } } printf("%lld %d\n", bn, best); return 0; }
