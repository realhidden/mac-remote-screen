#!/usr/bin/env python3
"""
ucode-bitfields.py ucode42_disasm.txt > ucode42_bf.txt

Re-render the d11 ucode disassembly with the field-encoded opcodes decoded
(b43-asm encoding: low byte = (width-1) << 4 | shift):

  2MS SRX   T = (A >> S) & mask(M+1)
  3MS ORX   T = (B & ~(mask << S)) | ((A << S) & (mask << S))   ("A -> T[hi:lo]")
  4MS JZX   jump if ((A >> S) & mask) == 0
  5MS JNZX  jump if ((A >> S) & mask) != 0
  6RB JNEXT jump if NOT condition R.B   (R = condition register, B = bit)
  7RB JEXT  jump if condition R.B; 7.F = always (unconditional jump)

The source disassembler shows every SCR as "SCR 0" and treats 2xx-5xx as
whole-word ops; operands are re-derived from the raw 16-bit codes here:
0x000-0x7FF ShmDir word (byte = 2*w), 0x1000-0x13FF IHR n at MMIO
0x400 + 2n (IHR 0x48 = 0x490 PSM branch-condition reg, IHR 0x80 = 0x500
TXE0_CTL), 0x14xx-0x16xx ShmIndir window, 0x1780+n SCR n, 0x1800+ IMM.
"""
import re
import sys

LINE = re.compile(r"PC:\s+([0-9A-F]+) Opcode:\s+([0-9A-F]+) \((\w+)\)"
                  r" Op0: ([0-9A-F]+) .*? Op1: ([0-9A-F]+) .*? Op2: ([0-9A-F]+)")


def opnd(v):
    if v >= 0x1800:
        return "0x%x" % (v - 0x1800)
    if v >= 0x1780:
        return "scr%x" % (v - 0x1780)
    if v >= 0x1400:
        return "ind[%03x]" % (v - 0x1000)
    if v >= 0x1000:
        n = v - 0x1000
        return "ihr%03x(@%03x)" % (n, 0x400 + 2 * n)
    return "shm[%03x]" % v


def field(op):
    width, shift = ((op >> 4) & 0xF) + 1, op & 0xF
    hi = shift + width - 1
    return "[%d]" % shift if width == 1 else "[%d:%d]" % (hi, shift)


def render(pc, op, name, a, b, t):
    cls = op >> 8
    if cls == 7 and op & 0xFF == 0x7F:
        return "goto %03x" % t
    if cls in (6, 7):
        c = op & 0xFF
        return "if %scond %x.%x goto %03x" % ("!" if cls == 6 else "",
                                             c >> 4, c & 0xF, t)
    if cls in (4, 5):
        return "if %s%s %s 0 goto %03x" % (opnd(a), field(op),
                                          "==" if cls == 4 else "!=", t)
    if cls == 3:
        if (op & 0xFF) == 0x78:            # 8 bits at 8: split constant
            if a >= 0x1800 and b >= 0x1800:
                return "%s = 0x%04x" % (opnd(t), ((a - 0x1800) << 8 |
                                                  (b - 0x1800)) & 0xffff)
        src = "%s with %s" % (opnd(a), opnd(b)) if b != t else opnd(a)
        return "%s%s = %s" % (opnd(t), field(op), src)
    if cls == 2:
        return "%s = %s%s" % (opnd(t), opnd(a), field(op))
    return "%s %s, %s -> %s" % (name, opnd(a), opnd(b),
                                ("%03x" % t) if name.startswith("J") or
                                name == "CALLS" else opnd(t))


def main():
    for line in open(sys.argv[1]):
        m = LINE.match(line)
        if not m:
            continue
        pc, op = int(m.group(1), 16), int(m.group(2), 16)
        a, b, t = (int(m.group(i), 16) for i in (4, 5, 6))
        name = m.group(3)
        if name == "CALLS":
            txt = "call %03x" % t
        elif name in ("RETS", "NAP", "NAP2"):
            txt = name.lower()
        else:
            txt = render(pc, op, name, a, b, t)
        print("%03x  %03x  %s" % (pc, op, txt))


if __name__ == "__main__":
    main()
