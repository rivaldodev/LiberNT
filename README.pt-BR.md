<div align="center">

<img src="packaging/icone/vitralnt-512.png" width="112" alt="Ícone do VitralNT">

# VitralNT

Dock, barra superior e ilha dinâmica de vidro para o [LiberNT](https://libernt.com).

[English](README.md) · **Português**

</div>

## Créditos

O VitralNT é uma adaptação do **[Vitral](https://github.com/Wawrzenieck/Vitral)**, criado por **Thiago Oliveira** ([@Wawrzenieck](https://github.com/Wawrzenieck)).
O desenho e as funções são do Vitral. Aqui o programa só é adaptado ao LiberNT, com a [autorização do autor](https://github.com/Wawrzenieck/Vitral/issues/1).

Para Windows 10 e 11, use o Vitral original. Esta versão não é feita nem mantida pelo autor do Vitral: problemas com o VitralNT não devem ser enviados a ele.

## Estado

Em adaptação. Ainda não foi testado no LiberNT.

## O que muda em relação ao Vitral

Base: Vitral 0.10.0, commit [`9607524`](https://github.com/Wawrzenieck/Vitral/commit/9607524c9556d0f659b5f8d664a5cb92e6564cdd). Mudanças feitas a partir de 27/12/2026:

- Nome e ícone próprios, como o autor pediu.
- Arquivos, janelas, chaves do Registro e pasta de configurações com nomes próprios. Os dois programas não se misturam.
- Sem aviso de versão nova. No lugar dele, as Configurações têm um crédito com o link do projeto original.
- Sem os pacotes MSIX e winget do Vitral.

O histórico do git guarda todas as mudanças. As do Vitral vêm antes das nossas.

## Compilar

Precisa do Rust estável e do Visual Studio Build Tools, com C++ e o Windows SDK.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\montar-instalador.ps1
```

## Licença

Copyright © 2026 Thiago Oliveira (Vitral). Copyright © 2026 dos autores do VitralNT, nas mudanças.

Programa livre, sob a [GNU GPL, versão 3](LICENSE), a mesma do Vitral. Sem garantia.
