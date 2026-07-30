const REG32_NAMES = ["eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi"];
const STOP_REGISTER_NAMES = [
  "eax",
  "ebx",
  "ecx",
  "edx",
  "esi",
  "edi",
  "ebp",
  "esp",
  "eip",
  "eflags",
  "fs0",
];

export function buildStopDetail(stopped, stack = null) {
  const kind = stoppedKey(stopped);
  const detail = {
    kind,
    step: null,
    eip: null,
    bytes: "",
    reason: stopReason(stopped),
    registers: null,
    stackTop: summarizeStackTop(stack),
    indirect: null,
    interpretation: null,
  };
  if (!stopped || typeof stopped !== "object") {
    if (kind === "FrameAdvanced") {
      detail.interpretation = "flip_or_normal_frame_advance";
    }
    return detail;
  }

  if (stopped.UnsupportedOpcode) {
    const opcode = stopped.UnsupportedOpcode;
    detail.step = Number.isFinite(Number(opcode.step)) ? Number(opcode.step) : null;
    detail.eip = opcode.eip != null ? normalizeHex(opcode.eip) : null;
    detail.bytes = normalizeOpcodeBytes(opcode.bytes);
    detail.reason = opcode.reason ?? detail.reason;
    detail.registers = mapStoppedRegisters(opcode.registers);
    detail.indirect = decodeIndirectControlTransfer(detail.bytes, opcode.registers);
    detail.interpretation = interpretUnsupportedOpcode(opcode);
    return detail;
  }

  if (stopped.UnsupportedApi) {
    const api = stopped.UnsupportedApi;
    detail.step = Number.isFinite(Number(api.step)) ? Number(api.step) : null;
    detail.eip = api.eip != null ? normalizeHex(api.eip) : null;
    detail.reason = api.name ?? detail.reason;
    detail.api = `${api.dll ?? "?"}!${api.name ?? "?"}`;
    detail.registers = mapStoppedRegisters(api.registers);
    detail.interpretation = "unsupported_api_shim";
    return detail;
  }

  if (stopped.MessageWait) {
    const wait = stopped.MessageWait;
    detail.step = Number.isFinite(Number(wait.step)) ? Number(wait.step) : null;
    detail.eip = wait.eip != null ? normalizeHex(wait.eip) : null;
    detail.reason = `message wait at tick ${wait.tick_count ?? wait.tickCount ?? "?"}`;
    detail.interpretation = "empty_message_queue_wait";
    return detail;
  }

  if (stopped.FrameAdvanced) {
    const source = Number(stopped.FrameAdvanced.source);
    detail.reason = `frame advanced source ${Number.isFinite(source) ? source : "?"}`;
    detail.interpretation =
      source === 2 || source === 3 ? "dirty_frame_advance" : "flip_or_normal_frame_advance";
    return detail;
  }

  return detail;
}

export function stoppedKey(stopped) {
  if (!stopped) {
    return null;
  }
  if (typeof stopped === "string") {
    return stopped;
  }
  return Object.keys(stopped)[0] ?? null;
}

export function stopReason(stopped) {
  if (!stopped || typeof stopped !== "object") {
    return null;
  }
  return stopped.UnsupportedOpcode?.reason ?? stopped.UnsupportedApi?.name ?? null;
}

export function normalizeHex(value) {
  if (value == null) {
    return null;
  }
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (trimmed.startsWith("0x")) {
      const parsed = Number.parseInt(trimmed.slice(2), 16);
      return Number.isFinite(parsed) ? `0x${toU32(parsed).toString(16).padStart(8, "0")}` : trimmed;
    }
    const parsed = Number(trimmed);
    if (Number.isFinite(parsed)) {
      return `0x${toU32(parsed).toString(16).padStart(8, "0")}`;
    }
    return trimmed;
  }
  if (!Number.isFinite(Number(value))) {
    return null;
  }
  return `0x${toU32(value).toString(16).padStart(8, "0")}`;
}

export function normalizeOpcodeBytes(bytes) {
  return String(bytes ?? "").trim().replace(/\s+/g, " ").toUpperCase();
}

export function decodeIndirectControlTransfer(byteText, registers = {}) {
  const bytes = parseOpcodeBytes(byteText);
  if (bytes.length < 2 || bytes[0] !== 0xff) {
    return null;
  }
  const modrm = bytes[1];
  const mod = (modrm >> 6) & 0x03;
  const group = (modrm >> 3) & 0x07;
  const rm = modrm & 0x07;
  const operation = group === 2 ? "call" : group === 4 ? "jmp" : null;
  if (!operation) {
    return null;
  }
  if (mod === 3) {
    const register = REG32_NAMES[rm];
    return {
      operation,
      mode: "register",
      expression: register,
      instruction: `${operation} ${register}`,
      target: normalizeHex(readDebugRegister(registers, register)),
    };
  }
  const decoded = decodeMemoryOperand(bytes, 2, mod, rm, registers);
  if (!decoded) {
    return null;
  }
  return {
    operation,
    mode: "memory",
    expression: decoded.expression,
    instruction: `${operation} dword ptr [${decoded.expression}]`,
    pointerAddress: normalizeHex(decoded.address),
    base: decoded.base,
    baseValue: decoded.base ? normalizeHex(readDebugRegister(registers, decoded.base)) : null,
    index: decoded.index,
    indexValue: decoded.index ? normalizeHex(readDebugRegister(registers, decoded.index)) : null,
    scale: decoded.scale,
    displacement: decoded.displacement,
  };
}

function summarizeStackTop(stack) {
  const words = stack?.words;
  if (!Array.isArray(words)) {
    return [];
  }
  return words.slice(0, 8).map((word) => ({
    index: Number(word.index),
    address: normalizeHex(word.address),
    value: normalizeHex(word.value),
    kind: word.kind ?? null,
  }));
}

function mapStoppedRegisters(registers) {
  if (!registers || typeof registers !== "object") {
    return null;
  }
  return Object.fromEntries(
    STOP_REGISTER_NAMES.filter((name) => registers[name] != null).map((name) => [
      name,
      normalizeHex(registers[name]),
    ]),
  );
}

function interpretUnsupportedOpcode(opcode) {
  const bytes = normalizeOpcodeBytes(opcode.bytes);
  const reason = String(opcode.reason ?? "");
  const eax = toU32(opcode.registers?.eax);
  const eip = toU32(opcode.eip);
  if (bytes.startsWith("64 A3")) {
    return "fs_absolute_store_opcode";
  }
  if (bytes.startsWith("FF 50") && eax === 0) {
    return "null_indirect_call_candidate";
  }
  if (eip === 0 || reason.includes("virtual address 0x00000000 is not mapped")) {
    return "null_eip_or_return_path_candidate";
  }
  if (reason.includes("is not mapped")) {
    return "unmapped_memory_operand_candidate";
  }
  return "missing_opcode_candidate";
}

function decodeMemoryOperand(bytes, offset, mod, rm, registers) {
  let cursor = offset;
  let base = REG32_NAMES[rm];
  let index = null;
  let scale = 1;
  let displacement = 0;
  if (rm === 4) {
    if (cursor >= bytes.length) {
      return null;
    }
    const sib = bytes[cursor++];
    scale = 1 << ((sib >> 6) & 0x03);
    const indexBits = (sib >> 3) & 0x07;
    const baseBits = sib & 0x07;
    index = indexBits === 4 ? null : REG32_NAMES[indexBits];
    base = baseBits === 5 && mod === 0 ? null : REG32_NAMES[baseBits];
  } else if (rm === 5 && mod === 0) {
    base = null;
  }
  if (mod === 0 && base === null) {
    if (cursor + 4 > bytes.length) {
      return null;
    }
    displacement = readI32Le(bytes, cursor);
  } else if (mod === 1) {
    if (cursor >= bytes.length) {
      return null;
    }
    displacement = signExtend8(bytes[cursor]);
  } else if (mod === 2) {
    if (cursor + 4 > bytes.length) {
      return null;
    }
    displacement = readI32Le(bytes, cursor);
  }

  const terms = [];
  let address = 0;
  if (base) {
    address = (address + readDebugRegister(registers, base)) >>> 0;
    terms.push(base);
  }
  if (index) {
    address = (address + Math.imul(readDebugRegister(registers, index), scale)) >>> 0;
    terms.push(scale === 1 ? index : `${index}*${scale}`);
  }
  address = (address + displacement) >>> 0;
  let expression = terms.join("+");
  if (displacement !== 0 || !expression) {
    const sign = expression && displacement >= 0 ? "+" : "";
    expression = `${expression}${sign}${formatDisplacement(displacement)}`;
  }
  return { expression, address, base, index, scale, displacement };
}

function parseOpcodeBytes(byteText) {
  return normalizeOpcodeBytes(byteText)
    .split(" ")
    .filter(Boolean)
    .map((part) => Number.parseInt(part, 16))
    .filter((value) => Number.isFinite(value) && value >= 0 && value <= 0xff);
}

function readDebugRegister(registers, name) {
  return toU32(registers?.[name]);
}

function toU32(value) {
  if (value == null) {
    return 0;
  }
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (trimmed.startsWith("0x")) {
      return Number.parseInt(trimmed.slice(2), 16) >>> 0;
    }
    return Number(trimmed) >>> 0;
  }
  return Number(value) >>> 0;
}

function signExtend8(value) {
  return value & 0x80 ? value - 0x100 : value;
}

function readI32Le(bytes, offset) {
  const unsigned =
    (bytes[offset] |
      (bytes[offset + 1] << 8) |
      (bytes[offset + 2] << 16) |
      (bytes[offset + 3] << 24)) >>>
    0;
  return unsigned > 0x7fffffff ? unsigned - 0x100000000 : unsigned;
}

function formatDisplacement(value) {
  const hexValue = `0x${(Math.abs(value) >>> 0).toString(16)}`;
  return value < 0 ? `-${hexValue}` : hexValue;
}
