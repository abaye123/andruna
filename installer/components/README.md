# Extra components

Packages of apps the user may add on the manager's page "Extra components"
([ADR 0286](../../docs/decisions/0286-extra-components.md)). They are not part
of the installer: they lie on a public server, with a signed list.

| File | Contents |
| --- | --- |
| `build_components.py` | Makes the zips and `catalogue.json` from folders, and checks them |
| `build_components_test.py` | Its tests: `python installer/components/build_components_test.py` |

## A package

One folder per package, named after its id (small letters, digits, `-`),
with the files to pack, no folders inside, and `component.json`, which is
not packed. The text of the licence (`LICENSE.txt`) must be among the files.

```json
{
  "version": "1.0.0",
  "min_andruna": "0.1.0-beta.1",
  "name": { "en": "...", "he": "..." },
  "description": { "en": "...", "he": "..." },
  "licences": [{ "id": "Apache-2.0", "url": "https://..." }],
  "source": "https://...",
  "install": [["base.apk", "split.apk"], ["another-app.apk"]]
}
```

- `licences`: every licence of the contents, a speech model's too, by SPDX
  id. The tool refuses one that is not in its list `LICENCES`.
- `source`: where the source code is. For the GPL family it must be the
  source of exactly this version.
- `install`: one list per app. The tool reads each app's package name and
  certificate from the APK. It refuses Google's.
- A new version of a package needs a higher `version`.

## Publish

Every list has all the packages offered, not only the new ones.

1. Make and check. The output folder must be empty or new:

   ```powershell
   python installer\components\build_components.py build <folders> <output>
   ```

2. Sign the list with Andruna's certificate from the Windows certificate
   store. This writes `<output>\catalogue.json.p7`:

   ```powershell
   signtool sign /sha1 $env:ANDRUNA_SIGN_THUMBPRINT /fd sha256 /p7 <output> /p7co 1.2.840.113549.1.7.1 /p7ce Embedded <output>\catalogue.json
   ```

3. Upload the zips first and `catalogue.json.p7` last, all to one folder.
   `catalogue.json` itself is not needed there. Leave the old zips for a
   while: a page that is open still has the old list.

The server must use https, and should send an `ETag` and answer `Range`
requests; without them a stopped download starts over.

The address of `catalogue.json.p7` goes into `ProductCatalogue` in
`ui/src/Andruna.Manager.Core/Components/ComponentSource.cs`. Until then the
page says that no packages are offered.

The list's serial number is the time (UTC), so each list is newer than the
one before. Andruna refuses an older list than it has seen: to take a package
back, publish a new list without it.
