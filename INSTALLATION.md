# Instalación y configuración

## 1. Preparar el Mac

VPS Monitor requiere macOS 13 o posterior. Para compilarlo necesitas las Command Line Tools y Rust 1.88 o posterior:

```bash
xcode-select --install
cargo --version   # si falta: https://rustup.rs
```

## 2. Preparar el acceso SSH

1. Comprueba que puedes entrar al servidor con la clave elegida y acepta la huella del host.
2. Si la clave tiene frase de paso, cárgala en un agente SSH accesible desde tu sesión gráfica: la app nunca pregunta nada.
3. Usa un usuario que pueda leer `/proc` y ejecutar `df`. Para detectar contenedores con problemas, debe poder ejecutar `docker ps`; es opcional.

El servidor debe ser Linux con `sh`, `awk` y `df`. Funciona con cualquier shell de inicio de sesión.

## 3. Preparar Coolify (opcional)

Crea un token de API de solo lectura. En la app se introduce la URL base de la instancia, por ejemplo `https://coolify.example.com`.

## 4. Instalar

```bash
zsh Scripts/install.sh
```

No uses `sudo`. El script compila, firma localmente, instala `~/Applications/VPSMonitor.app`, registra el inicio automático en `~/Library/LaunchAgents/com.vpsmonitor.app.plist` y comprueba que la app arranca. Si algo falla, restaura la versión anterior.

La firma local cambia en cada compilación, así que macOS puede volver a pedir los permisos de Keychain y de Automatización. Para conservarlos, firma con una identidad estable:

```bash
VPSMONITOR_SIGNING_IDENTITY='IDENTIDAD_DE_FIRMA' zsh Scripts/install.sh
```

## 5. Ajustes

Pulsa el icono de servidor en la barra de menús y elige **Ajustes…**.

- **VPS:** elige cuál editar, añade otro o elimínalo.
- **Host o IP, Usuario, Puerto:** los de tu conexión SSH.
- **Clave SSH:** ruta absoluta o que empiece por `~`. Déjala vacía para usar tu configuración de SSH.
- **Abrir SSH en:** Terminal, Ghostty (1.3 o posterior) o Warp. Con Terminal y Ghostty, macOS pide permiso la primera vez.
- **Coolify y Token:** déjalos vacíos si no lo usas.
- **Comprobar cada:** con el menú cerrado. Con el menú abierto, los recursos se actualizan cada 2 s.
- **Notificaciones:** avisos de macOS cuando algo falla y cuando se resuelve.

Nada se aplica hasta pulsar **Guardar**.

### Umbrales de los avisos

Por defecto avisa con la CPU o la memoria al 90 % durante 3 minutos, y con un disco al 85 %. Se pueden cambiar, entre 50 y 100, desde la terminal; después, reinicia la app:

```bash
defaults write com.vpsmonitor.app cpuAlertThreshold -float 80
defaults write com.vpsmonitor.app memoryAlertThreshold -float 80
defaults write com.vpsmonitor.app diskAlertThreshold -float 90
```

## 6. Desinstalar

```bash
launchctl bootout "gui/$UID/com.vpsmonitor.app" 2>/dev/null || true
pkill -x VPSMonitor
rm -f "$HOME/Library/LaunchAgents/com.vpsmonitor.app.plist"
rm -rf "$HOME/Applications/VPSMonitor.app"
```

Para borrar también los ajustes y los tokens (irreversible):

```bash
defaults delete com.vpsmonitor.app
for service in com.vpsmonitor.credentials com.vpsmonitor.credentials.v2 com.vpsmonitor.credentials.v3; do
    while security delete-generic-password -s "$service" >/dev/null 2>&1; do :; done
done
rm -f "$HOME/.warp/tab_configs/com_vpsmonitor_app_ssh.toml"
# Restos de las versiones 1.x:
rm -rf "$HOME/Library/Application Support/VPSMonitor" "$HOME/Library/Caches/vpsm"
```

## 7. Solución de problemas

El motivo de cada fallo aparece bajo el nombre del VPS; deja el cursor encima para leerlo completo.

- **SSH funciona en Terminal, pero no en la app:** comprueba la conexión sin preguntas con `ssh -o BatchMode=yes -o IdentitiesOnly=yes -p PUERTO -i CLAVE USUARIO@HOST true`. Suele faltar la huella en `known_hosts` o la clave en el agente.
- **Coolify rechazó el token:** revisa que siga vigente y que pueda leer proyectos, aplicaciones, servicios y bases de datos.
- **Falta el token de Coolify:** si denegaste el acceso a Keychain, reinicia la app y pulsa **Permitir siempre**.
- **No se abre Terminal o Ghostty:** concede el permiso en **Ajustes del Sistema > Privacidad y seguridad > Automatización**, o reinicia la decisión con `tccutil reset AppleEvents com.vpsmonitor.app`.
- **La app no aparece:** no está en el Dock, sino en la barra de menús. Ábrela con `open ~/Applications/VPSMonitor.app`.
