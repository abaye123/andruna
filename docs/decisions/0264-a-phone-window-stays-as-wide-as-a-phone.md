# 0264 - A phone window stays as wide as a phone

**Status:** accepted, 2026-12-25 (amends ADR 0109's fit to the work area;
the portrait phone is 412 x 829 dp since ADR 0284)

## Context
ADR 0109 opens an app's window as a phone, 412 x 915 dp, and scales it down
by one factor when it does not fit the monitor's work area. On the most
common laptops it does not fit: a 1920x1080 screen at 150% has about 640
effective pixels of height to give, and the window came out 265 to 280 dp
wide. No phone is that narrow (Android's lower limit is 320 dp), and layouts
made for phones cut off or cover their controls there. Reports 132 and 145
came from such windows (265 x 640); whether the width is what kept the user
of report 145 from the control they could not press is not known.

## Decision
- A phone or tablet preset that is scaled down keeps at least 360 dp on the
  short side of its content (its width in portrait), the width of a common
  small phone, as long as 95% of the work area has room for it. The long
  side is scaled as before. A 1920x1080 laptop at 150% opens a phone of
  about 360 x 607 dp.
- The window of a non-resizable app keeps the shape of its content: that
  content is laid out at the phone's full size and scaled, so its width in
  dp was never the problem.
- A saved placement that has exactly the size the old rule gave (a window
  that was only moved) gets the new size at its place. Any other saved size
  is the user's and stays.
- The smallest size a user can resize a window to does not change (ADR 0110).

## Consequences
- Apps on small and scaled screens get a `Configuration` a real phone has:
  sw360dp instead of about sw265dp.
- The window is less tall and slim than a current phone; an app sees a short
  phone, as with the keyboard or a split screen.
