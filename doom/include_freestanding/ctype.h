#ifndef _MINI_CTYPE_H
#define _MINI_CTYPE_H
static inline int toupper(int c) { return (c >= 'a' && c <= 'z') ? (c - ('a' - 'A')) : c; }
static inline int tolower(int c) { return (c >= 'A' && c <= 'Z') ? (c + ('a' - 'A')) : c; }
static inline int isdigit(int c) { return (c >= '0' && c <= '9'); }
static inline int isspace(int c) { return (c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\f' || c == '\v'); }
static inline int isalpha(int c) { return ((c >= 'A' && c <= 'Z') || (c >= 'a' && c <= 'z')); }
static inline int isalnum(int c) { return isalpha(c) || isdigit(c); }
#endif
