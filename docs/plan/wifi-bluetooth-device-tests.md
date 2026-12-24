# Tests with real devices: Wi-Fi and Bluetooth

Two parts, each on its own: Wi-Fi first, then [Bluetooth](#bluetooth).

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

# Bluetooth

What only a real radio and real devices can show (ADR 0268). About 20
minutes. Pairings that you make here can be removed in Windows' settings.

You need: a PC with Bluetooth, an Android phone, headphones already paired
with Windows, and if there is one a serial device (a scale, a printer, an
OBD adapter, a board with an HC-05). Install an app for serial Bluetooth
("Bluetooth terminal") in Andruna, and the same one on the phone.

## Finding and pairing
1. Open the app in Andruna and start a search. Android's question about
   nearby devices comes; choose "Don't allow": nothing is found.
2. Allow it on the app's page. Make the phone or the device visible and
   search again: it appears with its name, and the search ends by itself
   within about 15 seconds.
3. Choose it to pair. Windows' own window opens; cancel: the app says it is
   not paired. Again, and confirm (some devices want 0000 or 1234): the app
   shows it as paired, and so do Windows' settings.

## As a client
4. Connect to the serial device, or to the phone with its app waiting for a
   connection. Send text both ways; all of it arrives.
5. Send a long text (a page or more): complete and in order.
6. Disconnect in the app: the other side shows it. Connect again: it works
   at once.
7. Turn the device off, or walk away with it, while connected: within about
   half a minute the app says the connection ended.
8. Connect while the device is off: an error within about half a minute.
   Again, and press Back while it tries: the app does not hang.

## As a server
9. Let the app in Andruna wait for connections and connect from the phone.
   **Note whether the phone finds the service.** Send text both ways.
10. Close the app's window. The phone shows that the connection ended, and
    cannot connect again.

## Headphones
11. With the headphones off, open an app that shows them (or a player that
    says what it plays on): not connected.
12. Turn them on, wait until Windows plays through them, and look again
    after 10 seconds: connected. **Note whether the headset (calls) profile
    also shows as connected**, before and during a call or recording.
13. Turn on a paired phone that is no headset: it does not show as
    headphones.

## The radio
14. While connected, turn Bluetooth off in Windows: the connection ends, the
    app says Bluetooth is off, and a new connection fails at once. Turn it on
    and connect again.
