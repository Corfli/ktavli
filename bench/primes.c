#include <stdio.h>
static int is_prime(int n) { if (n < 2) return 0; for (int d = 2; d * d <= n; d++) if (n % d == 0) return 0; return 1; }
int main(void) { int c = 0; for (int n = 0; n < 300000; n++) if (is_prime(n)) c++; printf("%d\n", c); return 0; }
