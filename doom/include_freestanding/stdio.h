#ifndef _MINI_STDIO_H
#define _MINI_STDIO_H
#include <stddef.h>
#include <stdarg.h>
int snprintf(char *buf, size_t size, const char *fmt, ...);
int vsnprintf(char *buf, size_t size, const char *fmt, va_list ap);
int vsprintf(char *buf, const char *fmt, va_list ap);
int sprintf(char *buf, const char *fmt, ...);
int printf(const char *fmt, ...);
#endif
