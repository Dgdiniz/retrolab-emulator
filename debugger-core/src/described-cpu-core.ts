/**
 * A CPU its core describes as data.
 *
 * Most CPUs the debugger shows have a register layout written for them in
 * this package (`registers-core.ts`, `cpu-flags-core.ts`). A core may
 * instead describe a CPU itself: its name, and for each register its name,
 * its width in bits, its group, what it holds (the program counter, the
 * stack pointer, a status register) and, for a status register, its fields.
 * The debugger then builds the registers panel and the flags from that
 * description, with no layout written for the CPU. Such a CPU has the kind
 * `described`.
 *
 * The values come from the core's CPU state, by register name, as for
 * every other CPU: `{ registers: [{ name, value }], pc, flags }`, where
 * `flags` is the value of the CPU's status register.
 */

/** A part of a register: `bits` bits, from bit `lowBit` up. */
export interface DescribedField {
  name: string
  lowBit: number
  bits: number
}

/** One register of a described CPU. */
export interface DescribedRegister {
  name: string
  /** The group the core puts it in (`general`, `status`, `saved`, ...). */
  group: string
  /** Its width in bits. */
  bits: number
  /** It holds the address of the next instruction. */
  programCounter?: boolean
  /** It holds the stack pointer. */
  stackPointer?: boolean
  /** A status register: its one-bit fields are the CPU's flags. */
  status?: boolean
  /** The debugger cannot write it. */
  readOnly?: boolean
  /** Its parts, for a status register. */
  fields?: readonly DescribedField[]
}

/** A CPU as its core describes it. */
export interface DescribedCpu {
  /** The name the CPU selector shows. */
  name: string
  /** Its architecture, as the core names it. */
  architecture: string
  /** How many bits an address of its bus has. */
  addressBits: number
  /** Whether the core can step it one instruction at a time. */
  steppable: boolean
  registers: readonly DescribedRegister[]
}

/** One row of the registers panel of a described CPU. */
export interface DescribedRow {
  /** What the row shows: a register's name, or `register.field`. */
  name: string
  /** The register whose value it reads. */
  register: string
  /** How many hex digits the value takes. */
  digits: number
  /** For a field, its lowest bit and its width; absent for a whole register. */
  field?: { lowBit: number; bits: number }
}

/** The two columns of the registers panel of a described CPU. */
export interface DescribedColumns {
  leftHeader: string
  rightHeader: string
  left: DescribedRow[]
  right: DescribedRow[]
}

/** A register value as a core's state carries it. */
export type RegisterValue = number | bigint

/** The hex digits a value of `bits` bits takes, at least one. */
export function digitsForBits(bits: number): number {
  return Math.max(1, Math.ceil(bits / 4))
}

/** The CPU's status register: the first one marked `status`, if any. */
export function statusRegisterOf(cpu: DescribedCpu): DescribedRegister | undefined {
  return cpu.registers.find((register) => register.status === true)
}

/**
 * The panel's rows in the core's order, each register followed by its
 * fields wider than one bit (a one-bit field is a flag, shown with the
 * flags), split into two columns of the same length, the first one taking
 * the extra row.
 */
export function describedColumns(cpu: DescribedCpu): DescribedColumns {
  const rows: DescribedRow[] = []
  for (const register of cpu.registers) {
    rows.push({
      name: register.name,
      register: register.name,
      digits: digitsForBits(register.bits),
    })
    for (const field of register.fields ?? []) {
      if (field.bits < 2) continue
      rows.push({
        name: `${register.name}.${field.name}`,
        register: register.name,
        digits: digitsForBits(field.bits),
        field: { lowBit: field.lowBit, bits: field.bits },
      })
    }
  }
  const half = Math.ceil(rows.length / 2)
  return { leftHeader: 'Registers', rightHeader: '', left: rows.slice(0, half), right: rows.slice(half) }
}

/** The bits `[lowBit, lowBit + bits)` of `value`. */
export function fieldOf(value: RegisterValue, lowBit: number, bits: number): bigint {
  return BigInt.asUintN(bits, BigInt(value) >> BigInt(lowBit))
}

/**
 * The text of a row: its register's value, or the field's bits of it, in
 * upper-case hex of the row's width; `?` digits when the state has no
 * whole-number value for the register.
 */
export function describedRowValue(
  row: DescribedRow,
  value: RegisterValue | undefined,
): string {
  if (value === undefined || (typeof value === 'number' && !Number.isInteger(value))) {
    return '?'.repeat(row.digits)
  }
  const shown = row.field
    ? fieldOf(value, row.field.lowBit, row.field.bits)
    : BigInt.asUintN(row.digits * 4, BigInt(value))
  return shown.toString(16).toUpperCase().padStart(row.digits, '0')
}

/** The CPU's flags: the one-bit fields of its status register, set or not, in its order. */
export function describedFlags(
  cpu: DescribedCpu,
  statusValue: RegisterValue,
): Array<{ name: string; set: boolean }> {
  const status = statusRegisterOf(cpu)
  if (!status || (typeof statusValue === 'number' && !Number.isInteger(statusValue))) return []
  return (status.fields ?? [])
    .filter((field) => field.bits === 1)
    .map((field) => ({ name: field.name, set: fieldOf(statusValue, field.lowBit, 1) === 1n }))
}
