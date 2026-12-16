<div align="center">

# VPS Monitor

**Cómo están tus servidores y tu Coolify, desde la barra de menús de tu Mac.**

[![CI](https://github.com/Ibonarambarri/VPSMonitor/actions/workflows/ci.yml/badge.svg)](https://github.com/Ibonarambarri/VPSMonitor/actions/workflows/ci.yml)
![macOS 13+](https://img.shields.io/badge/macOS-13%2B-000000?logo=apple&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-nativo-B7410E?logo=rust&logoColor=white)
![Sin agente en el servidor](https://img.shields.io/badge/servidor-sin%20agente-4c6ef5)

<img src="docs/menu.png" alt="Menú de VPS Monitor con CPU, RAM, disco y proyectos de Coolify de dos servidores" width="420">

</div>

Un clic en el icono y ves, para cada VPS:

- **Recursos:** CPU, RAM y disco.
- **Coolify:** tus proyectos y cuántos recursos están en marcha. Cada proyecto se despliega para ver y abrir sus recursos.
- **Problemas:** solo aparecen si los hay. El icono de la barra cambia y macOS te avisa.

No hay nada que instalar en el servidor: basta con acceso SSH.

## Instalación

Necesitas macOS 13 o posterior, las Command Line Tools (`xcode-select --install`) y [Rust](https://rustup.rs) 1.88 o posterior.

```bash
git clone https://github.com/Ibonarambarri/VPSMonitor.git
cd VPSMonitor
zsh Scripts/install.sh
```

El script compila la app, la instala en `~/Applications` y activa el inicio automático. Para actualizar, haz `git pull` y vuelve a ejecutarlo. Los ajustes de las versiones 1.2 y 1.3 se conservan.

> [!NOTE]
> Tras cada compilación, Keychain puede pedir permiso una vez por token de Coolify: pulsa **Permitir siempre**.

La guía de [instalación y configuración](INSTALLATION.md) cubre los ajustes, la desinstalación y la solución de problemas.

## Cómo funciona

Es una app nativa de AppKit escrita en Rust. Casi todo el tiempo está dormida:

- Mantiene **una conexión SSH abierta por VPS**. Al otro lado, un [script de solo lectura](src/sample.sh) espera y responde con una muestra de `/proc` cuando se le pide. No se abre un proceso ni una conexión por comprobación.
- Discos, systemd y Docker se consultan como mucho cada 30 s.
- A Coolify se le piden los recursos como mucho cada 30 s, y la lista de proyectos cada 10 min o cuando aparece un entorno nuevo.
- Con el menú cerrado solo se actualiza el icono.

| Situación | Comportamiento |
| --- | --- |
| Menú abierto | Recursos cada **2 s** |
| Menú cerrado | Cada 10 s, 30 s, 1 min o 5 min, según elijas |
| Falla una comprobación | Se repite en 15 s como máximo; avisa tras **2 fallos seguidos** |
| CPU o memoria altas | Avisa solo si dura **3 minutos** |
| El Mac duerme o no tiene red | Se pausa y no cuenta como caída |

## Seguridad y privacidad

- **Solo lectura:** no modifica el servidor ni despliega nada en Coolify.
- Los tokens se guardan en Keychain y se pasan a `curl` por la entrada estándar, nunca como argumento.
- La clave SSH se usa desde su ubicación original y nunca se copia.
- Host, usuario y preferencias se guardan en `UserDefaults` (`com.vpsmonitor.app`).

Usa un usuario SSH con los mínimos privilegios, una clave dedicada y un token de Coolify de solo lectura.

## Desarrollo

```bash
cargo test
VPSMONITOR_DEMO=1 cargo run   # con datos de ejemplo
```

La prueba contra un servidor real se omite salvo que definas `VPSMONITOR_TEST_SSH_HOST` y `VPSMONITOR_TEST_SSH_KEY`.

## Licencia

Este repositorio todavía no incluye un archivo de licencia. Su publicación como repositorio público no concede por sí sola permisos de uso, copia, modificación o redistribución.
