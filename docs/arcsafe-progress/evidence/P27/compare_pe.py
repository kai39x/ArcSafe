"""Compare the two local P27 reference builds in memory (PE32+)."""
import hashlib
import json
from pathlib import Path
import struct


def normalized(path):
    data = bytearray(Path(path).read_bytes())

    def field(offset, fmt='<I'):
        return struct.unpack_from(fmt, data, offset)[0]

    pe = field(60)
    opt = pe + 24
    assert data[pe:pe+4] == b'PE\0\0' and field(opt, '<H') == 0x20b
    rva, size = struct.unpack_from('<II', data, opt + 112 + 6 * 8)
    table = opt + field(pe + 20, '<H')
    for i in range(field(pe + 6, '<H')):
        section = table + 40 * i
        start, length, raw = struct.unpack_from('<III', data, section + 12)
        if start <= rva and rva + size <= start + length:
            debug = raw + rva - start
            break
    else:
        raise ValueError('Missing debug directory')
    fields = {pe + 8: 4}
    assert size % 28 == 0
    for pos in range(debug, debug + size, 28):
        fields[pos + 4] = 4
        if field(pos + 12) == 2:
            pointer = field(pos + 24)
            assert data[pointer:pointer+4] == b'RSDS'
            fields[pointer + 4] = 16
    raw = bytes(data)
    for offset, width in fields.items():
        data[offset:offset+width] = bytes(width)
    return raw, data, fields


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('Enable assertions')
    a, x, offsets = normalized('target/p24/p24.exe')
    b, y, other = normalized('target/release/arcsafe.exe')
    assert offsets == other and x == y
    print(json.dumps(dict(reference=hashlib.sha256(a).hexdigest(), rebuilt=hashlib.sha256(b).hexdigest(),
                          changed=sum(i != j for i, j in zip(a, b, strict=True)), offsets=offsets,
                          normalized_sha256=hashlib.sha256(x).hexdigest()), indent=2))
