import { describe, expect, it } from 'vitest'
import {
  describedColumns,
  describedFlags,
  describedRowValue,
  digitsForBits,
  fieldOf,
  statusRegisterOf,
  type DescribedCpu,
} from '../src/described-cpu-core'

/** A 32-bit CPU described the way a core describes an ARM7TDMI. */
const ARM: DescribedCpu = {
  name: 'ARM7TDMI',
  architecture: 'ARM',
  addressBits: 32,
  steppable: true,
  registers: [
    ...Array.from({ length: 13 }, (_, i) => ({ name: `r${i}`, group: 'general', bits: 32 })),
    { name: 'sp', group: 'general', bits: 32, stackPointer: true },
    { name: 'lr', group: 'general', bits: 32 },
    { name: 'pc', group: 'general', bits: 32, programCounter: true },
    {
      name: 'cpsr',
      group: 'status',
      bits: 32,
      status: true,
      fields: [
        { name: 'N', lowBit: 31, bits: 1 },
        { name: 'Z', lowBit: 30, bits: 1 },
        { name: 'C', lowBit: 29, bits: 1 },
        { name: 'V', lowBit: 28, bits: 1 },
        { name: 'I', lowBit: 7, bits: 1 },
        { name: 'F', lowBit: 6, bits: 1 },
        { name: 'T', lowBit: 5, bits: 1 },
        { name: 'mode', lowBit: 0, bits: 5 },
      ],
    },
    { name: 'spsr', group: 'saved', bits: 32, readOnly: true },
  ],
}

describe('described-cpu-core > digitsForBits', () => {
  it('takes one hex digit per four bits, rounding up, and at least one', () => {
    expect(digitsForBits(32)).toBe(8)
    expect(digitsForBits(24)).toBe(6)
    expect(digitsForBits(5)).toBe(2)
    expect(digitsForBits(1)).toBe(1)
    expect(digitsForBits(0)).toBe(1)
  })
})

describe('described-cpu-core > statusRegisterOf', () => {
  it('finds the first register marked as a status register', () => {
    expect(statusRegisterOf(ARM)?.name).toBe('cpsr')
  })

  it('finds none in a CPU without one', () => {
    expect(statusRegisterOf({ ...ARM, registers: [{ name: 'a', group: 'general', bits: 8 }] })).toBeUndefined()
  })
})

describe('described-cpu-core > describedColumns', () => {
  it('keeps the core order, puts a wide field after its register and splits evenly', () => {
    const columns = describedColumns(ARM)
    const names = [...columns.left, ...columns.right].map((row) => row.name)
    expect(names).toEqual([
      'r0', 'r1', 'r2', 'r3', 'r4', 'r5', 'r6', 'r7', 'r8', 'r9', 'r10',
      'r11', 'r12', 'sp', 'lr', 'pc', 'cpsr', 'cpsr.mode', 'spsr',
    ])
    expect(columns.left).toHaveLength(10)
    expect(columns.right).toHaveLength(9)
    expect(columns.leftHeader).toBe('Registers')
    expect(columns.rightHeader).toBe('')
  })

  it('gives a field row the register it reads and its bits', () => {
    const mode = describedColumns(ARM).right.find((row) => row.name === 'cpsr.mode')
    expect(mode).toEqual({ name: 'cpsr.mode', register: 'cpsr', digits: 2, field: { lowBit: 0, bits: 5 } })
  })

  it('has no rows for a CPU that describes no register', () => {
    const columns = describedColumns({ ...ARM, registers: [] })
    expect(columns.left).toEqual([])
    expect(columns.right).toEqual([])
  })
})

describe('described-cpu-core > fieldOf', () => {
  it('takes the bits of a field from a number or a bigint', () => {
    expect(fieldOf(0x600000df, 0, 5)).toBe(0x1fn)
    expect(fieldOf(0x80000000, 31, 1)).toBe(1n)
    expect(fieldOf(0xff00n, 8, 8)).toBe(0xffn)
  })

  it("reads a negative number by its bits in two's complement", () => {
    expect(fieldOf(-1, 3, 4)).toBe(0xfn)
  })
})

describe('described-cpu-core > describedRowValue', () => {
  const row = { name: 'r0', register: 'r0', digits: 8 }

  it('shows a register in upper-case hex of its width', () => {
    expect(describedRowValue(row, 0xabc)).toBe('00000ABC')
    expect(describedRowValue(row, 0xdeadbeefn)).toBe('DEADBEEF')
  })

  it("shows a negative number by its bits in two's complement", () => {
    expect(describedRowValue(row, -1)).toBe('FFFFFFFF')
  })

  it('keeps a wider register whole', () => {
    expect(describedRowValue({ name: 'x', register: 'x', digits: 16 }, 0x0123456789abcdefn)).toBe('0123456789ABCDEF')
  })

  it('shows a field of its register', () => {
    expect(describedRowValue({ name: 'cpsr.mode', register: 'cpsr', digits: 2, field: { lowBit: 0, bits: 5 } }, 0x6000001f)).toBe('1F')
  })

  it('shows question marks when the state has no whole-number value', () => {
    expect(describedRowValue(row, undefined)).toBe('????????')
    expect(describedRowValue(row, Number.NaN)).toBe('????????')
    expect(describedRowValue(row, 1.5)).toBe('????????')
  })
})

describe('described-cpu-core > describedFlags', () => {
  it('reads the one-bit fields of the status register, in its order', () => {
    const flags = describedFlags(ARM, 0x600000df)
    expect(flags).toEqual([
      { name: 'N', set: false },
      { name: 'Z', set: true },
      { name: 'C', set: true },
      { name: 'V', set: false },
      { name: 'I', set: true },
      { name: 'F', set: true },
      { name: 'T', set: false },
    ])
  })

  it('takes the status value as a bigint too', () => {
    expect(describedFlags(ARM, 0x80000000n)[0]).toEqual({ name: 'N', set: true })
  })

  it('has no flags without a status register, or one with no fields', () => {
    expect(describedFlags({ ...ARM, registers: [] }, 0)).toEqual([])
    expect(describedFlags({ ...ARM, registers: [{ name: 's', group: 'status', bits: 8, status: true }] }, 0xff)).toEqual([])
  })

  it('has no flags for a status value that is not a whole number', () => {
    expect(describedFlags(ARM, Number.NaN)).toEqual([])
  })
})
