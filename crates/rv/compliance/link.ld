/* Code and data in separate segments, so qwill-rv's W^X check applies. */
ENTRY(_start)
SECTIONS
{
  . = 0x10000;
  .text : { *(.text*) }
  . = ALIGN(0x1000);
  .data : { *(.data*) *(.sdata*) *(.rodata*) *(.srodata*) *(.bss*) *(.sbss*) }
}
