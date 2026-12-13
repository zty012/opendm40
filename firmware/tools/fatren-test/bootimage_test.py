#!/usr/bin/env python3
"""Exercise BOOT.BMP via the generated USB volume and inspect what boot draws.

Build tools/fatren-test/main.rs with rustc --edition 2021 -O --cfg
'feature="vdisk"', then run this script with the resulting executable.
"""
import struct
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parent))
from vserve import VServe, W_OK, W_REFUSED

W, H = 480, 320
SECTOR = 512


def empty_spi(path):
    # The meter's 16 MiB FAT16 geometry (4 KiB sectors and clusters).
    blk = bytearray(4096)
    blk[:3] = b'\xeb\x3c\x90'
    struct.pack_into('<HBHBHHBH', blk, 11, 4096, 1, 1, 2, 512, 4096, 0xf8, 2)
    blk[510:512] = b'\x55\xaa'
    with path.open('wb') as f:
        f.write(blk)
        for lba in (1, 3):
            f.seek(lba * 4096)
            f.write(b'\xf8\xff\xff\xff')
        f.truncate(16 << 20)


def bmp(top_down):
    # Distinct left/right and top/bottom, with fully black runs to test
    # zero-filled staged sectors as well as the RGB565 conversion.
    rows = [(b'\x00\x00\xff' if y < H // 2 else b'\xff\x00\x00') * (W // 2)
            + (b'\x00\xff\x00' if top_down else b'\0\0\0') * (W // 2)
            for y in range(H)]
    expected = b''.join((b'\0\xf8' if y < H // 2 else b'\x1f\0') * (W // 2)
                        + (b'\xe0\x07' if top_down else b'\0\0') * (W // 2)
                        for y in range(H))
    pixels = b''.join(rows if top_down else reversed(rows))
    head = struct.pack('<2sIII IiiHHIIiiII', b'BM', 54 + len(pixels), 0, 54,
                       40, W, -H if top_down else H, 1, 24, 0, len(pixels), 0, 0, 0, 0)
    return head + pixels, expected


def stage(v, image, *, omit=None, name=b'BOOT    BMP', expect=W_OK):
    b = v.read(0)
    spc, reserved, fats, roots = struct.unpack_from('<BHBH', b, 13)
    fat_size = struct.unpack_from('<H', b, 22)[0]
    root = reserved + fats * fat_size
    data = root + roots * 32 // SECTOR
    count = (len(image) + spc * SECTOR - 1) // (spc * SECTOR)
    # Pick usable, free clusters from one FAT sector and fragment the chain
    # by reversing their order. Write the root and FAT before the data.
    fat = bytearray(v.read(reserved + 8))
    free = [i for i in range(SECTOR // 2) if fat[2*i:2*i+2] == b'\0\0'][:count]
    assert len(free) == count
    chain = tuple(8 * (SECTOR // 2) + i for i in reversed(free))
    directory = bytearray(v.read(root))
    i = next(i for i in range(0, SECTOR, 32) if directory[i] == 0)
    assert i + 32 < SECTOR
    directory[i:i + 11] = name
    directory[i + 11] = 0x20
    struct.pack_into('<HI', directory, i + 26, chain[0], len(image))
    assert v.write(root, directory) == expect
    if expect != W_OK:
        return
    for i, nxt in zip(reversed(free), chain[1:] + (0xffff,)):
        struct.pack_into('<H', fat, 2*i, nxt)
    for copy in range(fats):
        assert v.write(reserved + copy * fat_size + 8, fat) == W_OK
    for j, c in enumerate(chain):
        for k in range(spc):
            off = (j * spc + k) * SECTOR
            if off >= len(image):
                break
            if off // SECTOR != omit:
                assert v.write(data + (c - 2) * spc + k, image[off:off + SECTOR].ljust(SECTOR, b'\0')) == W_OK


def status(v):
    v._op(b'J')
    return v._1()


def draw(v):
    v._op(b'K')
    return v._r(W * H * 2) if v._1() else None


def eject(v):
    v.lock(False)
    v.idle(800)
    assert v.dialog() == 0  # The firmware install dialog is unrelated.
    return status(v)


def run(t, work):
    flash = work / 'flash.bin'
    flash.write_bytes(bytes(1 << 20))
    for name, n in [('UID.BIN', 12), ('OTP.BIN', 528), ('OPTBYTES.BIN', 16)]:
        (work / name).write_bytes(bytes(n))
    spi = work / 'spi.img'
    empty_spi(spi)

    def start(path=spi):
        v = VServe(t, str(path), str(flash), work.as_posix())
        v.tick(10)
        return v

    a, pixels_a = bmp(False)
    b, pixels_b = bmp(True)
    v = start()
    assert draw(v) is None
    stage(v, a, name=b'OTHER   BMP', expect=W_REFUSED)
    stage(v, a)
    v.idle(61_000, step=1000)
    assert status(v) == 0 and draw(v) is None
    assert eject(v) == 1 and draw(v) == pixels_a
    saved = Path(v.save())
    v.close()

    # Start new processes from the persisted flash, as at boot.
    for corrupt in ('signature', 'width', 'compression', 'offset', 'truncated', 'missing-sector', 'unplug'):
        v = start(saved)
        assert draw(v) == pixels_a
        bad = bytearray(b)
        if corrupt == 'signature':
            bad[0] = 0
        if corrupt == 'width':
            struct.pack_into('<I', bad, 18, W + 1)
        if corrupt == 'compression':
            struct.pack_into('<I', bad, 30, 1)
        if corrupt == 'offset':
            struct.pack_into('<I', bad, 10, 0xffffffff)
        if corrupt == 'truncated':
            bad = bad[:-1]
        stage(v, bad, omit=20 if corrupt == 'missing-sector' else None)
        if corrupt == 'unplug':
            v.bus_reset()
            v.idle(800)
            assert status(v) == 0
        else:
            assert eject(v) == 2, corrupt
        assert draw(v) == pixels_a, corrupt
        v.close()

    # Fail immediately before the first pixel block, a middle pixel block,
    # and the header commit (after all pixel blocks have been verified).
    for cut in (0, 37, 75):
        v = start(saved)
        stage(v, b)
        v._op(b'C', cut)
        assert v._1() == 0
        assert eject(v) == 3, cut
        assert draw(v) == pixels_a, cut
        v.close()

    v = start(saved)
    stage(v, b)
    assert eject(v) == 1 and draw(v) == pixels_b
    second = Path(v.save())
    v.close()
    v = start(second)
    assert draw(v) == pixels_b
    v._op(b'K', 1)
    assert v._1() == 1 and draw(v) is None
    reset = Path(v.save())
    v.close()
    v = start(reset)
    assert draw(v) is None
    v.close()
    print('BOOT.BMP: import, pixel order/color, replacement, invalid/incomplete uploads, power cuts, and reset passed')


if __name__ == '__main__':
    with TemporaryDirectory(dir='.') as path:
        run(str(Path(sys.argv[1]).resolve()), Path(path))
