__attribute__((noinline)) int other(int n) { return n * 3; }
static const char text[] = "hello";
int counter = 3;
int empty[4];
const char *names[2] = {text, "more"};
__attribute__((visibility("default"))) int start(int n) {
    counter += n;
    empty[n & 3] = counter;
    return other(counter) + names[n & 1][0];
}
int main(void) { return start(1); }
int mainCRTStartup(void) { return main(); }
