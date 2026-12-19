# 0230 - NFC through a PC/SC card reader

**Status:** accepted, 2026-12-18, by the maintainer

## Context
Apps read contactless cards (transit cards, for example) with
`NfcAdapter.enableReaderMode` or a foreground dispatch, and talk to the
card with `IsoDep` (ISO 14443-4). A PC has no NFC of its own, but USB
contactless readers are common, and Windows gives every one of them the
same interface, PC/SC (WinSCard). Until now `NFC_SERVICE` was not
registered (ADR 0075): `getSystemService` and `getDefaultAdapter`
answered null and `android.hardware.nfc` was not declared.

## Decision
- **sysd owns the readers** (new crate `andruna-nfc`). App processes never
  open them. The system server's `nfc` service (`NfcService`) asks sysd
  over the broker channel (kinds `NFC`, `NFC_REPLY`, `NFC_EVENT`).
  The readers are behind the trait `pcsc::Readers`; the product's
  implementation is WinSCard, and synthetic readers exist only in tests.
- **No reader, no NFC.** `android.hardware.nfc` (and `.nfc.any`) is
  declared, and the `nfc` service runs, only when a contactless reader is
  connected when the system server starts. Otherwise `getDefaultAdapter`
  answers null, as on a phone without NFC. `.nfc.hce` is never declared.
- **Contactless readers are known by name** (PC/SC has no property that
  says it: `PICC`, `NFC`, `Contactless`, `CL` and known models), or by a
  contactless card seen on them (an ATR of PC/SC part 3) since sysd
  started.
- **Plugging and unplugging.** Features are fixed while Android runs, and
  apps cache them. So a reader connected to a running Andruna that had
  none counts from the next start of the system server. When there was a
  reader, unplugging it turns NFC off (`isEnabled` false,
  `ACTION_ADAPTER_STATE_CHANGED`) and connecting one turns it on.
- **Who gets a card.** Only the app whose window has the focus, by its
  reader mode (for the types in its flags), else by its foreground
  dispatch, matched as Android does (technology lists, then filters). A
  card found while that app has no focus waits for it. Only the app that
  got the `Tag` may talk to the card. sysd looks for cards only while an
  app asked for them. `android.permission.NFC` is enforced as on Android.
  Starting or ending reader mode finds a card that stayed on the reader
  again, as a new tag; a foreground dispatch does not, since its intent
  pauses and resumes the app, which ends and starts the dispatch.
- **Cards.** The UID is PC/SC's `FF CA 00 00 00`, the ATS
  `FF CA 01 00 00`. A card with an ATS is type A (`IsoDep`, `NfcA`, its
  historical bytes); an ATR with the 8 bytes of an ATQB is type B
  (`IsoDep`, `NfcB`, application data and protocol information). PC/SC
  does not give the ATQA and SAK: the ATQA is empty and the SAK says only
  whether the card speaks ISO 14443-4 (`0x20`).
- **Commands.** `IsoDep.transceive` is `SCardTransmit`, at most 261 bytes
  (no extended APDUs). Class `FF` is refused: PC/SC keeps it for the
  reader itself. The card is connected exclusively, so no other program
  sends commands between an app's; shared when another program keeps it
  for half a second. PC/SC has no timeout: a command that takes longer
  than the app's (1 s unless set) fails for the app, and the card is reset
  when it ends. `close` resets the card. A card that is taken away gives
  `TagLostException`.
- **Privacy.** Card data goes only between the reader and the app. Logs
  carry statuses, never bytes of a card.

## Consequences
- An app that reads contactless cards works with a reader of about the
  price of a USB stick, and sees a phone without NFC when there is none.
- Not done, in quality-debt.md: NDEF, card emulation, starting an app by a
  card, raw type A and B frames, ATQA and SAK from the reader.
- framework.jar registers `NFC_SERVICE` (`aosp/framework/sources.toml`).
