# DC V and continuity Auto prototype

**Bench only.** Use isolated, current-limited low-voltage sources. Do not use
this build to check whether a circuit is de-energized. It does not detect all
weak or high-impedance sources. It does not display an AC voltage measurement.

Build from `firmware` with:

```sh
./build.sh --locked --no-default-features --features vdisk,ad2-isr,dmm-auto
```

This feature set omits the protocol decoders to leave room in zero-wait flash.
Select **Auto**, the first tab on the multimeter page. A confirmed short
sounds the buzzer and shows **SHORT** without selecting continuity mode.
Select a manual tab or leave the multimeter page to exit Auto. Auto does not persist across restarts.

Auto checks AD2 minimum and maximum in the 6 V DC row before switching on the
continuity source. The relay must still connect the test source to the input.
The probe uses the comparator and an AD2 peak window without waiting for
a resistance reading. A failed check stops the source before the relay
returns to DC V. An open test leads to a retry after at least 600 ms. A held
short also returns to DC V for a recheck after at most 1 s of normal polling,
so both the relay and the tone can repeat. The continuity row gives its AD2
input to Auto instead of the normal A-jack detection. AD1 and AD2 running
together can shift the displayed DC reading.

Before enabling Auto by default, measure both the first correct readout and
the first tone from probe contact. Observe the test source directly when a
resistor or short is replaced with an external voltage without an open gap.
Include positive and negative DC, zero-average AC, high source impedance,
and charged capacitors. Check the effect on DC accuracy, detection thresholds,
relay use with open probes, and tone gaps with a held short. The host tests do
not validate any of those analog properties.
