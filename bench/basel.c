#include <stdio.h>
int main(void) {
    double s = 0;
    for (int i = 1; i <= 100000000; i++) {
        double x = i;
        s += 1.0 / (x * x);
    }
    printf("%.15g\n", s);
    return 0;
}
