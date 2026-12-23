    .section .text.start, "ax", @progbits
    .global _start
    .type _start, @function
_start:
    ! Save callee-saved registers & PR on Casio OS / HLE native stack
    sts.l   pr, @-r15
    mov.l   r14, @-r15
    mov.l   r13, @-r15
    mov.l   r12, @-r15
    mov.l   r11, @-r15
    mov.l   r10, @-r15
    mov.l   r9, @-r15
    mov.l   r8, @-r15

    ! Copy .data from flash LMA to RAM VMA (4-byte aligned by linker script)
    mov.l   .L_data_lma, r4
    mov.l   .L_data_start, r5
    mov.l   .L_data_end, r6
.L_copy_data:
    cmp/hs  r6, r5
    bt      .L_copy_done
    mov.l   @r4+, r0
    mov.l   r0, @r5
    bra     .L_copy_data
    add     #4, r5
.L_copy_done:

    ! Zero .bss (4-byte aligned by linker script)
    mov.l   .L_bss_start, r5
    mov.l   .L_bss_end, r6
    mov     #0, r0
.L_zero_bss:
    cmp/hs  r6, r5
    bt      .L_zero_done
    mov.l   r0, @r5
    bra     .L_zero_bss
    add     #4, r5
.L_zero_done:

    ! Call main(0, NULL)
    mov     #0, r4
    mov     #0, r5
    mov.l   .L_main, r0
    jsr     @r0
    nop

    ! Restore callee-saved registers and return cleanly to Casio OS / HLE
    mov.l   @r15+, r8
    mov.l   @r15+, r9
    mov.l   @r15+, r10
    mov.l   @r15+, r11
    mov.l   @r15+, r12
    mov.l   @r15+, r13
    mov.l   @r15+, r14
    lds.l   @r15+, pr
    rts
    mov     #1, r0

    .align 2
.L_data_lma:        .long __data_lma
.L_data_start:      .long __data_start
.L_data_end:        .long __data_end
.L_bss_start:       .long __bss_start
.L_bss_end:         .long __bss_end
.L_main:            .long _main

! ---------------------------------------------------------------------------
! Casio OS / HLE syscall thunks (0x80010070 trampoline, syscall ID in r0)
! ---------------------------------------------------------------------------
    .section .text, "ax", @progbits
    .align 2
    .global _casio_get_vram
_casio_get_vram:
    mov.l   .L_syscall_tramp, r2
    mov.l   .L_sys_get_vram, r0
    jmp     @r2
    nop

    .align 2
    .global _casio_put_disp_dd
_casio_put_disp_dd:
    mov.l   .L_syscall_tramp, r2
    mov.l   .L_sys_put_disp_dd, r0
    jmp     @r2
    nop

    .align 2
    .global _casio_clr_vram
_casio_clr_vram:
    mov.l   .L_syscall_tramp, r2
    mov.l   .L_sys_clr_vram, r0
    jmp     @r2
    nop

    .align 2
.L_syscall_tramp:   .long 0x80010070
.L_sys_get_vram:    .long 0x00000135
.L_sys_put_disp_dd: .long 0x00000028
.L_sys_clr_vram:    .long 0x00000143
