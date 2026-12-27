<div align="center">

<img src="packaging/icone/vitralnt-512.png" width="112" alt="VitralNT icon">

# VitralNT

A glass dock, top bar and dynamic island for [LiberNT](https://libernt.com).

**English** · [Português](README.pt-BR.md)

</div>

## Credits

VitralNT is an adaptation of **[Vitral](https://github.com/Wawrzenieck/Vitral)**, created by **Thiago Oliveira** ([@Wawrzenieck](https://github.com/Wawrzenieck)).
The design and the features are the author's work. This version only adapts the program to LiberNT, with the [author's permission](https://github.com/Wawrzenieck/Vitral/issues/1).

On Windows 10 and 11, use the original Vitral. Its author does not make or maintain this version, so please do not send VitralNT problems there.

## Status

Work in progress. Not tested on LiberNT yet.

## Changes from Vitral

Base: Vitral 0.10.0, commit [`9607524`](https://github.com/Wawrzenieck/Vitral/commit/9607524c9556d0f659b5f8d664a5cb92e6564cdd). Changes made from 2026-12-27 on:

- Its own name and icon, as the author asked.
- Its own names for files, windows, Registry keys and the settings folder. The two programs do not mix.
- No new version notice. In its place, Settings has a credit with the link to the original project.
- Without Vitral's MSIX and winget packages.

The git history keeps every change. Vitral's own commits come before ours.

## Build

You need stable Rust and Visual Studio Build Tools with C++ and the Windows SDK.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\montar-instalador.ps1
```

## License

Copyright © 2026 Thiago Oliveira (Vitral). Changes copyright © 2026 the VitralNT authors.

Free software under the [GNU GPL, version 3](LICENSE), the same license as Vitral. No warranty.
