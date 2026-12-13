#!/usr/bin/env python3
"""Send MIDI files through the generated USB volume, then test Gallery."""
import struct
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

sys.path.insert(0, str(Path(__file__).resolve().parent))
from bootimage_test import empty_spi, stage, eject, status
from vserve import VServe, W_REFUSED


def song():
    # At PPQ 96: 500 ms for the first quarter, then 1000 ms for the second.
    tempo = bytes.fromhex('00 ff 51 03 07 a1 20 60 ff 51 03 0f 42 40 60 ff 2f 00')
    # Running status and a zero-velocity Note On end C4. Skip a large event.
    notes = bytes.fromhex('00 ff 7f 81 80 00') + bytes(16384)
    notes += bytes.fromhex('00 90 3c 64 60 3c 00 00 40 64 00 43 64 60 ff 2f 00')
    return (b'MThd' + struct.pack('>IHHH', 6, 1, 2, 96)
            + b''.join(b'MTrk' + struct.pack('>I', len(t)) + t for t in (tempo, notes)))


def run(host, gallery, work):
    flash = work / 'flash.bin'
    flash.write_bytes(bytes(1 << 20))
    for name, n in [('UID.BIN', 12), ('OTP.BIN', 528), ('OPTBYTES.BIN', 16)]:
        (work / name).write_bytes(bytes(n))
    spi = work / 'spi.img'
    empty_spi(spi)
    data = song()

    def start(path=spi, **kw):
        v = VServe(host, str(path), str(flash), work.as_posix(), **kw)
        v.tick(10)
        return v

    name = b'SONG    MID'
    v = start(ro=True)
    stage(v, data, name=name, expect=W_REFUSED)
    v.close()
    for failure in ('unplug', 'incomplete', 'bad signature'):
        v = start()
        stage(v, data if failure != 'bad signature' else b'BAD!' + data[4:],
              name=name, omit=2 if failure == 'incomplete' else None)
        if failure == 'unplug':
            v.bus_reset()
            v.idle(800)
            assert status(v) == 0
        else:
            assert eject(v) == 5, failure
        assert name not in Path(v.save()).read_bytes()[:9 * 4096], failure
        v.close()

    v = start()
    stage(v, data, name=name)
    v.idle(61_000, step=1000)
    assert status(v) == 0
    assert eject(v) == 4
    saved = v.save()
    v.close()
    if gallery:
        subprocess.run([gallery, 'midi', saved], check=True)
    v = start(Path(saved))
    stage(v, data, name=name)
    assert eject(v) == 5  # Does not replace an existing song.
    v.close()
    print('ok: MIDI USB staging, safe eject, incomplete transfer and duplicate')


if __name__ == '__main__':
    with TemporaryDirectory(dir='.') as tmp:
        run(sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else None, Path(tmp).resolve())
