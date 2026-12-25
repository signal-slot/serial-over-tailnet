"""Two-part case for the serial-over-tailnet adapter board, revision 1.

Board: hardware/board at commit 0affa90 (revision 1, made 2026-11-09). Revision 2
moved the parts and does not fit.
35.2 x 26.7 x 1.6 mm. Coordinates are the board's, from KiCad: x along the board
(USB-C A at x = 0, B at x = 35.2), y down from the antenna edge (y = 0) to the
UART header edge (y = 26.7), z up from the bed with the component (top) side up.
KiCad's y runs down the page, so these axes are left-handed: every part is built
in them and then mirrored in y (MIRROR) before export, which gives the board's
real handedness. Without the mirror the case fits a mirror image of the board.

The board drops into the tray, its back on two ledges; the lid goes over it and
its four posts hold the board down. The lid's walls slip outside a lip on the
tray's long walls (friction fit). Both parts print without supports: the tray
floor down, the lid upside down (top on the bed).

    python3 case.py              # writes tray.stl and lid.stl here
    python3 case.py --assembly   # also assembly.stl: tray, lid and a stand-in board

Needs manifold3d and trimesh.
"""
import os
import sys

import manifold3d as mf
import numpy as np
import trimesh

OUT = os.path.dirname(os.path.abspath(__file__))

# --- board (revision 1) ---
PCB_L, PCB_W, PCB_T = 35.2, 26.7, 1.6
USB_Y = 12.0             # both receptacles' centre line
USB_W, USB_H = 8.94, 3.26  # HRO TYPE-C-31-M-12 shell, sits on the top side
USB_OVER = 0.99          # the shell sticks out past each short edge by this much
HDR_X = (16.60, 24.22)   # UART header holes, G TX RX V from the left; pins leave the y = 26.7 edge
HDR_H = 2.54             # right-angle header body on the top side
SW2_X = 30.7             # VREF slide switch on the back, knob over the y = 26.7 edge
SW1_XY = (4.3, 20.7)     # BOOT button on the back (TS-1187A, 5.1 mm square)
LED_XY = (10.6, 22.5)    # D1 on the top
TOP_H = USB_H            # tallest part on the top (module 2.4, header 2.54)
BACK_H = 1.5             # tallest part on the back (BOOT button)

# --- case ---
FLOOR = 1.2
ROOF = 1.2
WALL = 1.6               # long walls (y)
END_WALL = 0.8           # lid's short walls, in front of the USB-C shells
CLR = 0.4                # board edge to wall
UNDER = BACK_H + 0.5     # room under the board
ABOVE = TOP_H + 0.45     # room above the board
LIP_T, LIP_H, FIT = 0.7, 2.0, 0.1

Z_PCB = FLOOR + UNDER
Z_TOP = Z_PCB + PCB_T
Z_CEIL = Z_TOP + ABOVE
H = Z_CEIL + ROOF

CX0, CX1 = -USB_OVER - 0.2, PCB_L + USB_OVER + 0.2   # cavity above the board (USB shells)
CY0, CY1 = -CLR, PCB_W + CLR
X0, X1 = CX0 - END_WALL, CX1 + END_WALL
Y0, Y1 = CY0 - WALL, CY1 + WALL


def box(x0, y0, z0, x1, y1, z1):
    return mf.Manifold.cube([x1 - x0, y1 - y0, z1 - z0]).translate([x0, y0, z0])


def cyl(x, y, z0, z1, d, n=48):
    return mf.Manifold.cylinder(z1 - z0, d / 2, d / 2, n).translate([x, y, z0])


def union(parts):
    out = parts[0]
    for p in parts[1:]:
        out = out + p
    return out


def tray():
    body = box(X0, Y0, 0, X1, Y1, Z_TOP)
    # long walls rise as a lip inside the lid's walls (not across the header window)
    lip = [box(X0 + 1.5, Y0 + WALL - LIP_T, Z_TOP - 0.01, X1 - 1.5, Y0 + WALL, Z_TOP + LIP_H),
           box(X0 + 1.5, Y1 - WALL, Z_TOP - 0.01, HDR_X[0] - 1.27 - 0.8, Y1 - WALL + LIP_T, Z_TOP + LIP_H),
           box(HDR_X[1] + 1.27 + 0.8, Y1 - WALL, Z_TOP - 0.01, X1 - 1.5, Y1 - WALL + LIP_T, Z_TOP + LIP_H)]
    body = body + union(lip)
    # cavity under the board; at board height the short walls hold the board's ends
    cut = [box(CX0, CY0, FLOOR, CX1, CY1, Z_PCB),
           box(-0.3, CY0, Z_PCB - 0.01, PCB_L + 0.3, CY1, Z_TOP + 0.01)]
    # VREF switch knob: a notch in the header-side wall, open at the rim
    cut.append(box(SW2_X - 2.5, CY1 - 0.01, Z_PCB - 2.0, SW2_X + 2.5, Y1 + 0.01, Z_TOP + 0.01))
    # BOOT: a flap cut free on three sides, with a nub under the button
    bx, by = SW1_XY
    flap_w, flap_l, slot = 5.0, 7.0, 0.6
    cut.append(box(bx - flap_w / 2 - slot, by - flap_l / 2, -0.01, bx - flap_w / 2, by + flap_l / 2 + slot, FLOOR + 0.01))
    cut.append(box(bx + flap_w / 2, by - flap_l / 2, -0.01, bx + flap_w / 2 + slot, by + flap_l / 2 + slot, FLOOR + 0.01))
    cut.append(box(bx - flap_w / 2 - slot, by + flap_l / 2, -0.01, bx + flap_w / 2 + slot, by + flap_l / 2 + slot, FLOOR + 0.01))
    body = body - union(cut)
    # ledges under the board's back, where the back has no parts
    ledges = [box(0.5, CY0, FLOOR - 0.01, PCB_L - 0.5, 2.0, Z_PCB),
              box(8.5, 24.0, FLOOR - 0.01, 25.8, CY1, Z_PCB)]
    nub = cyl(bx, by, FLOOR - 0.01, Z_PCB - BACK_H - 0.2, 2.4)
    return body + union(ledges) + nub


def lid():
    body = box(X0, Y0, Z_TOP, X1, Y1, H)
    cut = [box(CX0, CY0, Z_TOP - 0.01, CX1, CY1, Z_CEIL),
           # the tray's lip goes in here
           box(X0 + 1.5 - FIT, Y0 + WALL - LIP_T - FIT, Z_TOP - 0.01, X1 - 1.5 + FIT, Y1 - WALL + LIP_T + FIT, Z_TOP + LIP_H + 0.2)]
    # USB-C windows in the short walls, open at the rim
    for x0, x1 in ((X0 - 0.01, CX0 + 0.01), (CX1 - 0.01, X1 + 0.01)):
        cut.append(box(x0, USB_Y - USB_W / 2 - 0.35, Z_TOP - 0.01, x1, USB_Y + USB_W / 2 + 0.35, Z_TOP + USB_H + 0.35))
    # UART header window: the pins and a 4-way Dupont housing pass through
    cut.append(box(HDR_X[0] - 1.27 - 0.4, CY1 - 0.01, Z_TOP - 0.01, HDR_X[1] + 1.27 + 0.4, Y1 + 0.01, Z_TOP + HDR_H + 0.4))
    # light from the LED
    cut.append(cyl(*LED_XY, Z_CEIL - 0.01, H + 0.01, 2.0))
    body = body - union(cut)
    # posts that hold the board down, on bare corners of its top
    posts = [box(1.0, 0.5, Z_TOP + 0.05, 5.0, 4.5, Z_CEIL + 0.01),
             box(PCB_L - 5.0, 0.5, Z_TOP + 0.05, PCB_L - 1.0, 4.5, Z_CEIL + 0.01),
             box(1.0, 24.0, Z_TOP + 0.05, 5.0, PCB_W - 0.3, Z_CEIL + 0.01),
             box(PCB_L - 5.0, 24.0, Z_TOP + 0.05, PCB_L - 1.0, PCB_W - 0.3, Z_CEIL + 0.01)]
    return body + union(posts)


def mesh(m):
    g = m.to_mesh()
    return trimesh.Trimesh(np.asarray(g.vert_properties)[:, :3], np.asarray(g.tri_verts), process=True)


def board():
    parts = [box(0, 0, Z_PCB, PCB_L, PCB_W, Z_TOP),
             box(9.9, 0.05, Z_TOP, 25.3, 20.55, Z_TOP + 2.4)]
    for x in (-USB_OVER, PCB_L + USB_OVER - 7.3):
        parts.append(box(x, USB_Y - USB_W / 2, Z_TOP, x + 7.3, USB_Y + USB_W / 2, Z_TOP + USB_H))
    parts.append(box(HDR_X[0] - 1.27, 24.2, Z_TOP, HDR_X[1] + 1.27, 26.74, Z_TOP + HDR_H))
    parts.append(box(HDR_X[0] - 0.3, 26.7, Z_TOP + 0.97, HDR_X[1] + 0.3, 32.74, Z_TOP + 1.57))
    parts.append(box(SW2_X - 4, 23.5, Z_PCB - 1.4, SW2_X + 4, 26.3, Z_PCB))
    parts.append(box(SW2_X - 0.725, 26.3, Z_PCB - 1.0, SW2_X + 0.725, 27.6, Z_PCB - 0.4))
    parts.append(box(SW1_XY[0] - 2.55, SW1_XY[1] - 2.55, Z_PCB - BACK_H, SW1_XY[0] + 2.55, SW1_XY[1] + 2.55, Z_PCB))
    return union(parts)


def MIRROR(m):
    """KiCad (y down) to right-handed coordinates: mirror in y."""
    return m.mirror([0, 1, 0])


if __name__ == "__main__":
    t, l, b = (MIRROR(f()) for f in (tray, lid, board))
    for name, m in (("tray", t), ("lid", l), ("board", b)):
        print(f"{name}: volume {m.volume():.1f} mm3, genus {m.genus()}, bounds {np.round(m.bounding_box(), 2).tolist()}")
    # collisions between the board and either part (should be empty)
    for name, m in (("tray", t), ("lid", l)):
        v = (m ^ b).volume()
        print(f"board overlaps {name}: {v:.3f} mm3")
    print(f"tray/lid overlap: {(t ^ l).volume():.3f} mm3")
    mesh(t).export(os.path.join(OUT, "tray.stl"))
    # lid printed upside down: roof on the bed
    lf = mesh(l)
    lf.apply_transform(trimesh.transformations.rotation_matrix(np.pi, [1, 0, 0]))
    lf.apply_translation([0, 0, -lf.bounds[0][2]])
    lf.export(os.path.join(OUT, "lid.stl"))
    if "--assembly" in sys.argv[1:]:
        trimesh.util.concatenate([mesh(t), mesh(l), mesh(b)]).export(os.path.join(OUT, "assembly.stl"))
    print("outside:", round(X1 - X0, 2), "x", round(Y1 - Y0, 2), "x", round(H, 2), "mm")
