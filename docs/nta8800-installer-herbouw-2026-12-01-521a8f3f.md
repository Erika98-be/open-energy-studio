# NTA 8800 installerherbouw — 1 december 2026

De [CI-run op broncommit `521a8f3f`](https://github.com/Erika98-be/open-energy-studio/actions/runs/46635647556) is driemaal gestart. Pogingen 2 en 3 slaagden beide met de NTA-gate en Linux-, Windows- en macOS-desktopjobs; de optionele `nta-build-evidence`-job is overgeslagen. De pakketten van poging 2 zijn vóór de volgende herstart afzonderlijk gedownload. De pakketten van poging 3 zijn daarna afzonderlijk gedownload. Alle acht pakketbestanden zijn met `scripts/verify-nta-installer.mjs` tegen hun eigen manifest en de volledige broncommit `521a8f3fd42bbade6fc42f364d68c83969a2adf4` gecontroleerd.

| Pakket | Bytes poging 2 / 3 | SHA-256 poging 2 / 3 | Bytegelijk |
| --- | ---: | --- | --- |
| Linux `.deb` | 9.783.164 / 9.783.164 | `a8193f0ee81f819095ef596e82fd18c70beba5141449a298340a1c36b02a8a07` / gelijk | ja |
| Linux AppImage | 86.882.808 / 86.882.808 | `6404f3a81214711826e4e9572c93edcebe7dea7d8fe73fb384d10e279de61c45` / gelijk | ja |
| Windows NSIS | 7.686.730 / 7.686.730 | `ae6ad963da384e40c2137d65bf0005ef3caf2c3d88691ecdace455d27fa36887` / gelijk | ja |
| macOS universele DMG | 18.077.366 / 18.077.380 | `68917bc3475a8ff039c42e33fe8d9756554f3f94adab55fe625f0b58c048ac40` / `53d46ae89be28818a7cc942653e3e5bec55a138468fddf7f69546bbc3176b84c` | nee |

Met `7z` uitgepakt hebben beide DMG's dezelfde vier gewone bestandspaden en voor elk bestand dezelfde SHA-256, inclusief de universele app-binary. Bij beide pakketten negeerde `7z` de bedoelde `/Applications`-link als onveilig pad (exitcode 2). De CI koppelde beide DMG's wel alleen-lezen en controleerde de app voor x86_64 en arm64 en de `/Applications`-link. De uitpakvergelijking dekt geen HFS+-metadata of volledig installatiegedrag.

Een nadere `7z l -slt`-inspectie van de bewaarde DMG's toont verschillende tijdstempels in het HFS+-bestandssysteem zelf. De volumetijden zijn voor poging 2 `Created = 2026-12-01 13:39:28` en `Modified = 2026-12-01 14:39:37`, tegenover `2026-12-01 15:48:03` en `2026-12-01 16:48:19` voor poging 3. Ook de app-binary heeft verschillende HFS+-`Created`, `Modified` en `Accessed`-waarden, terwijl de uitgepakte bestandsbytes gelijk zijn. Dit wijst op buildtijdafhankelijke pakketmetadata als minstens één oorzaak van het hashverschil; zonder volledige DMG-/HFS+-veldvergelijking is niet vastgesteld dat dit de enige oorzaak is. De `4.hfs`-inhoud heeft in beide pakketten dezelfde ongecomprimeerde grootte van 63.963.136 bytes, maar verschillende gecomprimeerde groottes van 18.066.101 en 18.066.110 bytes.

Dit bevestigt bytegelijke herbouw voor de drie Linux- en Windows-pakketformaten binnen dezelfde GitHub-runnerklassen en dezelfde broncommit. De macOS-DMG is opnieuw niet bytegelijk; een reproduceerbaar macOS-pakket blijft open. De eerste poging is niet in deze bytevergelijking opgenomen, omdat een herstart de eerdere artefacten uit de run-API verwijderde voordat ze waren gedownload. Geen van deze bouwproeven toetst een NTA-rekenuitkomst, onafhankelijke referentiecasus, visuele desktopwerking of attestering.
