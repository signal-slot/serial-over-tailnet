# Case for the adapter board, revision 1

A two-part case for our adapter board as made in revision 1 (hardware/board at commit 0affa90).
Revision 2 moved the UART header and the slide switch and added mounting holes, and does not fit.

| File | Part | Print orientation |
| --- | --- | --- |
| `tray.stl` | tray, holds the board from below | floor on the bed |
| `lid.stl` | lid, goes over the component side | roof on the bed |

Outer size 39.2 × 30.7 × 9.7 mm.
Both parts print without supports.

- `case.py`: the source (Python with manifold3d and trimesh); every dimension is a constant at the top. `python3 case.py` writes the two STLs; `--assembly` also writes `assembly.stl`, both parts with a stand-in board, for a look.

The positions come from revision 1's KiCad board.
KiCad's y runs down the page, so the parts are built in those coordinates and mirrored in y before export; without that the case fits a mirror image of the board.
The script also checks that the stand-in board, the tray and the lid do not overlap.

The board drops into the tray with its back down and rests on two ledges where the back has no parts.
The lid's four posts hold it from above.
The lid fits over a lip on the tray's long walls by friction.

| On the board | In the case |
| --- | --- |
| both USB-C ports | windows in the lid's short walls; the receptacle sits about 1 mm behind the outer face |
| UART header (G, TX, RX, V) | window in the lid's long wall, for the pins and a 4-way Dupont housing |
| VREF slide switch (back, knob over the edge) | notch in the tray's wall |
| BOOT button (back) | flap in the tray's floor, cut free on three sides, with a nub under the button |
| LED | 2 mm hole in the lid's roof |

## Status

Not yet tried on a board.
These are guesses until then: 2.0 mm under the board for the tallest part on the back (BOOT button, taken as 1.5 mm), 0.1 mm play in the lid's fit, and how the BOOT flap feels.
