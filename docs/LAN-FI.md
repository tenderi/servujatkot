# Servujatkot LANeilla

## Lähetys käyntiin

Käynnistä palvelin selostuskoneella ja jätä se käyntiin.

```sh
servujatkot serve --theme nordic-beer --lang fi
```

Jos käytät Windowsin PowerShelliä, korvaa komennon alussa oleva
`servujatkot` nimellä `.\servujatkot.exe`.

1. Avaa [ohjaamo](http://127.0.0.1:3000/control).
2. Lisää OBS:ään pelikaappauksen yläpuolelle selainlähde. Aseta leveydeksi
   1920 ja korkeudeksi 1080. Osoite on `http://127.0.0.1:3000/dota/program`.
3. **Esikatsele** avaa mallin uuteen välilehteen. Näkymän painike vie sen
   heti lähetykseen. **Pelkkä peli** piilottaa grafiikat.

[Valintoja voi kokeilla ilman peliä](http://127.0.0.1:3000/dota/draft/full/demo?theme=nordic-beer&lang=fi&still=1).
Oikeaa ottelua varten tee ensin [Dotan asetukset](../README.md#2-install-into-dota).
Seuraa peliä katsojana tai selostajana. Tarkista ohjaamosta, että paketteja
saapuu ja valintatiedot näkyvät.

## Illan kulku

- **Alkaa pian** ja **Tauko** käyttävät samaa viestiä ja ajastinta.
  Ajastin käynnistyy heti, kun tallennat sen. Nolla minuuttia piilottaa
  kellon. Näkymä ei vaihdu itsestään ajan loppuessa.
- **Otteluesittely** näyttää joukkueet ja kokoonpanot. Jos pelistä puuttuu
  tietoja, syötä joukkueiden nimet ja tallenna ne. Lisää sitten sarjan
  tiedot ja enintään viisi pelaajaa per joukkue pilkuilla eroteltuina.
  Paina **Tallenna sarja**. Tyhjät kentät käyttävät pelin tietoja.
- **Valinnat** täyttää ruudun. **Valintapalkki** jättää pelin näkyviin.
  Jos animaatiot nykivät, lisää selainlähteen osoitteen loppuun `?still=1`.
- **Pelaajaesittely** näyttää valitsemasi pelaajan ja saatavilla olevat
  julkiset tilastot. Valitse ensin nimi kohdasta **Esiteltävä pelaaja**.
- **Sarjatilanne** näyttää otteluvoitot. Tarkista tulos ennen **Voitto**-näkymää.
  Jos peli ei kerro voittajaa, valitse se itse ja tallenna sarja.

**Nollaa ottelu** tyhjentää myös sarjan tiedot, ajastimen ja käsin tehdyt
korjaukset. Lähetys palaa aloitusruutuun. Teema ja kieli säilyvät, kunnes
suljet palvelimen.
