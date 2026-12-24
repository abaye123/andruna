# Tests with real devices: Wi-Fi

What only a real adapter and a real device can show (ADR 0267). About 15
minutes. Do it when the PC's connection may stop for a while. Write down for
each step: worked, or what you saw.

You need: a PC on Wi-Fi, a phone with a hotspot (called "the hotspot"
below; set a password), and if there is one a smart lamp, plug or vacuum in
setup mode, with its Android app installed in Andruna.

## Before
1. Note the name of the Wi-Fi network the PC is on ("home").
2. In a terminal: `netsh wlan show profiles`. Keep the list.

## Names and scans
3. Install an app that lists Wi-Fi networks and open it. Android's location
   question comes; choose "Don't allow". The list is empty and the current
   network has no name.
4. Allow location on the app's page and open the app again. Windows may ask
   for location once: allow it. The list shows the networks, and "home" with its
   signal.
5. Turn off Windows' location for desktop apps (Settings, Privacy, Location).
   The list is empty again, and the app does not crash. Turn it back on.

## A device's network
6. Start the setup in the device's app. A window asks whether to connect to
   the device's network, names the app, and says that the PC leaves its own.
   Choose Cancel: the app says it failed, and the PC never left "home".
7. Again, and choose the network. The PC joins it, and the app finds the
   device. **Note whether the app can talk to the device**: this also tests
   Windows' "public network" rule.
8. When the app is done, the PC is back on "home" within half a minute.

## The way back
9. Join again as in step 7, and close the app's window: back on "home".
10. Join again, and end `andruna-sysd.exe` in the Task Manager: back on
    "home" within a minute, without starting Andruna.
11. Join again, and choose "home" by hand in Windows' network list: the PC
    stays on "home" and the app says the connection was lost.
12. Join again and hold the PC's power button until it is off. After
    starting Windows and Andruna the PC is on "home".
13. `netsh wlan show profiles` again: the same list as in step 2.

## Without Wi-Fi
14. Turn Wi-Fi off in Windows: the app says that Wi-Fi is off, and a setup
    fails with a message, without a window.
