/* Minimal freestanding C library for fx-9860GII DOOM (zero newlib bloat). */

#include <stddef.h>
#include <stdint.h>
#include <stdarg.h>

int errno = 0;

void *memcpy(void *dst, const void *src, size_t n)
{
    uint8_t *d = (uint8_t *)dst;
    const uint8_t *s = (const uint8_t *)src;
    if ((((uintptr_t)d | (uintptr_t)s) & 3u) == 0u) {
        uint32_t *d32 = (uint32_t *)d;
        const uint32_t *s32 = (const uint32_t *)s;
        while (n >= 4u) {
            *d32++ = *s32++;
            n -= 4u;
        }
        d = (uint8_t *)d32;
        s = (const uint8_t *)s32;
    }
    while (n--) {
        *d++ = *s++;
    }
    return dst;
}

void *memmove(void *dst, const void *src, size_t n)
{
    uint8_t *d = (uint8_t *)dst;
    const uint8_t *s = (const uint8_t *)src;
    if (d == s || n == 0u) return dst;
    if (d < s) {
        while (n--) *d++ = *s++;
    } else {
        d += n;
        s += n;
        while (n--) *--d = *--s;
    }
    return dst;
}

void *memset(void *dst, int c, size_t n)
{
    uint8_t *d = (uint8_t *)dst;
    uint8_t b = (uint8_t)c;
    if (n >= 4u && (((uintptr_t)d) & 3u) == 0u) {
        uint32_t w = (uint32_t)b;
        w |= w << 8;
        w |= w << 16;
        uint32_t *d32 = (uint32_t *)d;
        while (n >= 4u) {
            *d32++ = w;
            n -= 4u;
        }
        d = (uint8_t *)d32;
    }
    while (n--) {
        *d++ = b;
    }
    return dst;
}

int memcmp(const void *a, const void *b, size_t n)
{
    const uint8_t *pa = (const uint8_t *)a;
    const uint8_t *pb = (const uint8_t *)b;
    while (n--) {
        if (*pa != *pb) return (int)*pa - (int)*pb;
        pa++;
        pb++;
    }
    return 0;
}

size_t strlen(const char *s)
{
    const char *p = s;
    while (*p) p++;
    return (size_t)(p - s);
}

char *strcpy(char *dst, const char *src)
{
    char *d = dst;
    while ((*d++ = *src++) != '\0') {}
    return dst;
}

char *strncpy(char *dst, const char *src, size_t n)
{
    size_t i = 0;
    for (; i < n && src[i] != '\0'; i++) dst[i] = src[i];
    for (; i < n; i++) dst[i] = '\0';
    return dst;
}

char *strcat(char *dst, const char *src)
{
    char *d = dst + strlen(dst);
    while ((*d++ = *src++) != '\0') {}
    return dst;
}

int strcmp(const char *a, const char *b)
{
    while (*a && (*a == *b)) { a++; b++; }
    return (int)(uint8_t)*a - (int)(uint8_t)*b;
}

int strncmp(const char *a, const char *b, size_t n)
{
    while (n--) {
        if (*a != *b || *a == '\0') return (int)(uint8_t)*a - (int)(uint8_t)*b;
        a++;
        b++;
    }
    return 0;
}

static inline int to_lower_ascii(int c)
{
    return (c >= 'A' && c <= 'Z') ? (c + ('a' - 'A')) : c;
}

char *strupr(char *s)
{
    for (char *p = s; *p; p++) {
        if (*p >= 'a' && *p <= 'z') *p = (char)(*p - ('a' - 'A'));
    }
    return s;
}

char *strlwr(char *s)
{
    for (char *p = s; *p; p++) {
        if (*p >= 'A' && *p <= 'Z') *p = (char)(*p + ('a' - 'A'));
    }
    return s;
}

int strcasecmp(const char *a, const char *b)
{
    while (*a && to_lower_ascii((uint8_t)*a) == to_lower_ascii((uint8_t)*b)) {
        a++;
        b++;
    }
    return to_lower_ascii((uint8_t)*a) - to_lower_ascii((uint8_t)*b);
}

int strncasecmp(const char *a, const char *b, size_t n)
{
    while (n--) {
        int ca = to_lower_ascii((uint8_t)*a);
        int cb = to_lower_ascii((uint8_t)*b);
        if (ca != cb || *a == '\0') return ca - cb;
        a++;
        b++;
    }
    return 0;
}

char *strchr(const char *s, int c)
{
    char ch = (char)c;
    while (*s) {
        if (*s == ch) return (char *)s;
        s++;
    }
    return ch == '\0' ? (char *)s : NULL;
}

char *strrchr(const char *s, int c)
{
    char ch = (char)c;
    const char *last = NULL;
    while (*s) {
        if (*s == ch) last = s;
        s++;
    }
    return ch == '\0' ? (char *)s : (char *)last;
}

char *strstr(const char *haystack, const char *needle)
{
    if (!*needle) return (char *)haystack;
    size_t nlen = strlen(needle);
    for (const char *p = haystack; *p; p++) {
        if (*p == *needle && strncmp(p, needle, nlen) == 0) {
            return (char *)p;
        }
    }
    return NULL;
}

int atoi(const char *s)
{
    int sign = 1;
    int val = 0;
    while (*s == ' ' || *s == '\t' || *s == '\n' || *s == '\r') s++;
    if (*s == '-') { sign = -1; s++; }
    else if (*s == '+') { s++; }
    while (*s >= '0' && *s <= '9') {
        val = val * 10 + (*s - '0');
        s++;
    }
    return sign * val;
}

int abs(int v)
{
    return v < 0 ? -v : v;
}

char *itoa(int val, char *buf, int base)
{
    static const char digits[] = "0123456789abcdef";
    char tmp[16];
    int len = 0;
    unsigned int u;
    char *p = buf;
    if (base < 2 || base > 16) {
        *p = '\0';
        return buf;
    }
    if (val < 0 && base == 10) {
        *p++ = '-';
        u = (unsigned int)(-(val + 1)) + 1u;
    } else {
        u = (unsigned int)val;
    }
    if (u == 0u) {
        tmp[len++] = '0';
    } else {
        while (u > 0u && len < (int)sizeof(tmp)) {
            tmp[len++] = digits[u % (unsigned int)base];
            u /= (unsigned int)base;
        }
    }
    while (len > 0) *p++ = tmp[--len];
    *p = '\0';
    return buf;
}

/* Minimal vsnprintf / snprintf / sprintf covering %s, %c, %d, %i, %u, %x, %X, %p, %%, width/zero-pad */
static void put_ch(char *buf, size_t size, size_t *pos, char ch)
{
    if (*pos + 1u < size) {
        buf[*pos] = ch;
    }
    (*pos)++;
}

static void put_uint(char *buf, size_t size, size_t *pos, unsigned int val,
                     unsigned int base, int upper, int width, char pad)
{
    char tmp[16];
    int len = 0;
    const char *digits = upper ? "0123456789ABCDEF" : "0123456789abcdef";
    if (val == 0u) {
        tmp[len++] = '0';
    } else {
        while (val > 0u && len < (int)sizeof(tmp)) {
            tmp[len++] = digits[val % base];
            val /= base;
        }
    }
    while (len < width) {
        put_ch(buf, size, pos, pad);
        width--;
    }
    while (len > 0) {
        put_ch(buf, size, pos, tmp[--len]);
    }
}

int vsnprintf(char *buf, size_t size, const char *fmt, va_list ap)
{
    size_t pos = 0;
    while (*fmt) {
        if (*fmt != '%') {
            put_ch(buf, size, &pos, *fmt++);
            continue;
        }
        fmt++;
        char pad = ' ';
        int width = 0;
        if (*fmt == '-') fmt++;
        if (*fmt == '0') { pad = '0'; fmt++; }
        while (*fmt >= '0' && *fmt <= '9') {
            width = width * 10 + (*fmt - '0');
            fmt++;
        }
        int prec = -1;
        if (*fmt == '.') {
            fmt++;
            prec = 0;
            while (*fmt >= '0' && *fmt <= '9') {
                prec = prec * 10 + (*fmt - '0');
                fmt++;
            }
        }
        while (*fmt == 'l' || *fmt == 'h' || *fmt == 'z') fmt++;
        char spec = *fmt ? *fmt++ : '\0';
        if (prec > 0 && (spec == 'd' || spec == 'i' || spec == 'u' || spec == 'x' || spec == 'X')) {
            if (prec > width) width = prec;
            pad = '0';
        }
        switch (spec) {
            case '%':
                put_ch(buf, size, &pos, '%');
                break;
            case 'c':
                put_ch(buf, size, &pos, (char)va_arg(ap, int));
                break;
            case 's': {
                const char *s = va_arg(ap, const char *);
                if (!s) s = "(null)";
                int slen = (int)strlen(s);
                while (slen < width) { put_ch(buf, size, &pos, ' '); width--; }
                while (*s) put_ch(buf, size, &pos, *s++);
                break;
            }
            case 'd':
            case 'i': {
                int v = va_arg(ap, int);
                unsigned int u;
                if (v < 0) {
                    put_ch(buf, size, &pos, '-');
                    if (width > 0) width--;
                    u = (unsigned int)(-(v + 1)) + 1u;
                } else {
                    u = (unsigned int)v;
                }
                put_uint(buf, size, &pos, u, 10u, 0, width, pad);
                break;
            }
            case 'u':
                put_uint(buf, size, &pos, va_arg(ap, unsigned int), 10u, 0, width, pad);
                break;
            case 'x':
                put_uint(buf, size, &pos, va_arg(ap, unsigned int), 16u, 0, width, pad);
                break;
            case 'X':
                put_uint(buf, size, &pos, va_arg(ap, unsigned int), 16u, 1, width, pad);
                break;
            case 'p':
                put_ch(buf, size, &pos, '0');
                put_ch(buf, size, &pos, 'x');
                put_uint(buf, size, &pos, (unsigned int)(uintptr_t)va_arg(ap, void *), 16u, 0, 8, '0');
                break;
            default:
                if (spec) put_ch(buf, size, &pos, spec);
                break;
        }
    }
    if (size > 0u) {
        buf[pos < size ? pos : (size - 1u)] = '\0';
    }
    return (int)pos;
}

int snprintf(char *buf, size_t size, const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    int r = vsnprintf(buf, size, fmt, ap);
    va_end(ap);
    return r;
}

int vsprintf(char *buf, const char *fmt, va_list ap)
{
    return vsnprintf(buf, 4096u, fmt, ap);
}

int sprintf(char *buf, const char *fmt, ...)
{
    va_list ap;
    va_start(ap, fmt);
    int r = vsnprintf(buf, 4096u, fmt, ap);
    va_end(ap);
    return r;
}

/* Tiny bump allocator for any incidental non-zone malloc calls */
static uint8_t s_mini_heap[2048] __attribute__((aligned(8)));
static size_t s_mini_heap_pos = 0;

void *malloc(size_t sz)
{
    sz = (sz + 7u) & ~7u;
    if (s_mini_heap_pos + sz > sizeof(s_mini_heap)) return NULL;
    void *p = &s_mini_heap[s_mini_heap_pos];
    s_mini_heap_pos += sz;
    return p;
}

void *calloc(size_t n, size_t sz)
{
    size_t total = n * sz;
    void *p = malloc(total);
    if (p) memset(p, 0, total);
    return p;
}

void free(void *p) { (void)p; }

void *memchr(const void *s, int c, size_t n)
{
    const uint8_t *p = (const uint8_t *)s;
    uint8_t ch = (uint8_t)c;
    while (n--) {
        if (*p == ch) return (void *)p;
        p++;
    }
    return NULL;
}

int printf(const char *fmt, ...)
{
    (void)fmt;
    return 0;
}

extern volatile int g_doom_quit;

void exit(int status)
{
    (void)status;
    g_doom_quit = 1;
    for (;;) {}
}

void abort(void)
{
    exit(1);
}

/* Simple iterative heapsort (zero recursion stack usage) for qsort */
static void swap_bytes(uint8_t *a, uint8_t *b, size_t size)
{
    while (size--) {
        uint8_t tmp = *a;
        *a++ = *b;
        *b++ = tmp;
    }
}

void qsort(void *base, size_t nmemb, size_t size, int (*compar)(const void *, const void *))
{
    if (nmemb < 2u || size == 0u) return;
    uint8_t *arr = (uint8_t *)base;

    /* Build max-heap */
    for (size_t start = nmemb / 2u; start > 0u; ) {
        start--;
        size_t root = start;
        for (;;) {
            size_t child = root * 2u + 1u;
            if (child >= nmemb) break;
            if (child + 1u < nmemb &&
                compar(arr + child * size, arr + (child + 1u) * size) < 0) {
                child++;
            }
            if (compar(arr + root * size, arr + child * size) < 0) {
                swap_bytes(arr + root * size, arr + child * size, size);
                root = child;
            } else {
                break;
            }
        }
    }

    /* Extract elements */
    for (size_t end = nmemb - 1u; end > 0u; end--) {
        swap_bytes(arr, arr + end * size, size);
        size_t root = 0u;
        for (;;) {
            size_t child = root * 2u + 1u;
            if (child >= end) break;
            if (child + 1u < end &&
                compar(arr + child * size, arr + (child + 1u) * size) < 0) {
                child++;
            }
            if (compar(arr + root * size, arr + child * size) < 0) {
                swap_bytes(arr + root * size, arr + child * size, size);
                root = child;
            } else {
                break;
            }
        }
    }
}
