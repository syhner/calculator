#ifndef LOOPY_TIME_H
#define LOOPY_TIME_H

#include <stdint.h>

uint32_t fx_get_ms(void);
int I_GetTime_FX9860(void);

static inline uint32_t loopy_get_ms(void) { return fx_get_ms(); }
static inline void rprof_sample(void) {}

#endif
