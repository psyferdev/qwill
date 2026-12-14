// A minimal riscv-tests environment for qwill-rv: user mode only, no CSRs,
// no traps. A test ends with `ecall` (a7 = 0): a0 = 0 means pass, anything
// else is the number of the failing test case.
#ifndef QWILL_RISCV_TEST_H
#define QWILL_RISCV_TEST_H

#define TESTNUM gp

#define RVTEST_RV64U .macro init; .endm
#define RVTEST_RV32U RVTEST_RV64U

#define RVTEST_CODE_BEGIN  \
        .text;             \
        .align 2;          \
        .globl _start;     \
_start:                    \
        li TESTNUM, 0;

#define RVTEST_CODE_END unimp

#define RVTEST_PASS        \
        li a0, 0;          \
        li a7, 0;          \
        ecall;

#define RVTEST_FAIL        \
        mv a0, TESTNUM;    \
        bnez a0, 1f;       \
        li a0, -1;         \
1:      li a7, 0;          \
        ecall;

#define EXTRA_DATA
#define RVTEST_DATA_BEGIN EXTRA_DATA .data; .align 4; .global begin_signature; begin_signature:
#define RVTEST_DATA_END .align 4; .global end_signature; end_signature:

#endif
