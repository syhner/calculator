#ifndef _MINI_STDLIB_H
#define _MINI_STDLIB_H
#include <stddef.h>
void *malloc(size_t sz);
void *calloc(size_t n, size_t sz);
void free(void *p);
int atoi(const char *s);
char *itoa(int val, char *buf, int base);
int abs(int v);
void exit(int status);
void qsort(void *base, size_t nmemb, size_t size, int (*compar)(const void *, const void *));
#endif
