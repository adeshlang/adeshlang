// C baselines for the fixed native_core gate sizes. Build one case at a
// time with -DCASE=name -DSIZE=n. Use the same input as its Rust reference.
#include <stdint.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>

static void *storage(size_t count, size_t width) {
    void *p = calloc(count, width);
    if (!p) abort();
    return p;
}

static void array_fill_sum(int64_t n) {
    int64_t *a = storage(n, sizeof *a);
    for (int64_t i = 0; i < n; ++i) a[i] = (i * 7) & 1023;
    int64_t sum = 0;
    for (int64_t i = 0; i < n; ++i) sum += a[i];
    printf("%" PRId64 "\n", sum);
    free(a);
}

static void bubble_sort(int64_t n) {
    int64_t *a = storage(n, sizeof *a);
    int64_t x = 12345, check = 0;
    for (int64_t i = 0; i < n; ++i) {
        x = (x * 1103 + 12289) % 65536;
        a[i] = x;
    }
    for (int64_t i = 0; i < n; ++i) {
        for (int64_t j = 0; j < n - 1 - i; ++j) {
            int64_t p = a[j], q = a[j+1];
            if (p > q) { a[j] = q; a[j+1] = p; }
        }
    }
    for (int64_t i = 0; i < n; ++i) check = (check * 31 + a[i]) % 1000003;
    printf("%" PRId64 "\n", check);
    free(a);
}

static void matmul(int64_t n) {
    double *a = storage(n*n, sizeof *a);
    double *b = storage(n*n, sizeof *b);
    double *c = storage(n*n, sizeof *c);
    for (int64_t i = 0; i < n; ++i) {
        for (int64_t j = 0; j < n; ++j) {
            a[i*n+j] = i+j+1;
            b[i*n+j] = i-j;
        }
    }
    for (int64_t i = 0; i < n; ++i) {
        for (int64_t j = 0; j < n; ++j) {
            double sum = 0.5;
            for (int64_t k = 0; k < n; ++k) sum += a[i*n+k] * b[k*n+j];
            c[i*n+j] = sum;
        }
    }
    double total = 0;
    for (int64_t i = 0; i < n*n; ++i) total += c[i];
    printf("%.17g\n", total + 0.25);
    free(a); free(b); free(c);
}

static void nbody(int64_t n) {
    double px[] = {0,4,8,12,15}, py[] = {0,1,4,14,25};
    double vx[] = {0,0.5,0.25,0.125,0.0625}, vy[] = {0,0.25,0.5,0.0625,0.125};
    const double m[] = {40,0.5,0.25,0.125,0.0625};
    for (int64_t step = 0; step < n; ++step) {
        for (int i = 0; i < 5; ++i) {
            for (int j = 0; j < 5; ++j) {
                if (i == j) continue;
                double dx = px[i]-px[j], dy = py[i]-py[j];
                double d2 = dx*dx + dy*dy + 1;
                double f = m[j]*0.001 / (d2*d2);
                vx[i] -= dx*f;
                vy[i] -= dy*f;
            }
        }
        for (int i = 0; i < 5; ++i) {
            px[i] += vx[i]*0.001;
            py[i] += vy[i]*0.001;
        }
    }
    double e = 0;
    for (int i = 0; i < 5; ++i) e += m[i]*(vx[i]*vx[i] + vy[i]*vy[i]);
    printf("%.17g\n", e);
}

static void string_scan(int64_t n) {
    char *s = storage(n+1, 1);
    for (int64_t i = 0; i < n; ++i) s[i] = i%3 == 0 ? 'a' : 'b';
    int64_t hits = 0;
    for (int64_t i = 0; i < n; ++i) hits += s[i] == 'a';
    printf("%" PRId64 "\n", hits);
    free(s);
}

static void struct_update(int64_t n) {
    struct { int64_t x,y,z; } p = {1,2,3};
    for (int64_t i = 0; i < n; ++i) {
        p.x = (p.x+p.y) & 65535;
        p.y = (p.y+p.z+i) & 65535;
        p.z ^= p.x;
    }
    printf("%" PRId64 "\n", p.x+p.y+p.z);
}

static int64_t fib(int64_t n) {
    return n < 2 ? n : fib(n-1) + fib(n-2);
}

static void calls(int64_t n) {
    int64_t h = 7;
    for (int64_t i = 0; i < n*10000; ++i) h = ((h*31)^i) & 1048575;
    printf("%" PRId64 "\n", fib(n)+h);
}

typedef struct Node { struct Node *left, *right; } Node;
static Node *build(int64_t depth) {
    Node *node = storage(1, sizeof *node);
    if (depth) {
        node->left = build(depth-1);
        node->right = build(depth-1);
    }
    return node;
}
static int64_t count(Node *node) {
    return node->left ? 1 + count(node->left) + count(node->right) : 1;
}
static void release(Node *node) {
    if (node->left) { release(node->left); release(node->right); }
    free(node);
}
static void binary_trees(int64_t n) {
    int64_t total = 0;
    for (int i = 0; i < 4; ++i) {
        Node *tree = build(n);
        total += count(tree);
        release(tree);
    }
    printf("%" PRId64 "\n", total);
}

int main(void) {
    volatile int64_t size = SIZE;
    CASE(size);
    return 0;
}
