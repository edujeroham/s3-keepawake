# S3 Keep-Awake

Utilidad para Windows que evita que unos parlantes con **auto-apagado por silencio** se queden dormidos mientras los usás conectados por cable. Está pensada y probada para los **Beoplay S3** por entrada de línea (AUX).

> Proyecto independiente, **sin relación con Bang & Olufsen**. "Beoplay" y "Bang & Olufsen" son marcas de sus respectivos dueños.

## El problema

Los Beoplay S3 entran en reposo tras unos 10 segundos de "silencio" en la entrada AUX, y tardan 2 a 3 segundos en despertar cuando vuelve el sonido. Entre pausas, o al empezar un video, se pierde el comienzo del audio.

## Cómo funciona

1. Lee el **medidor de nivel de Windows** (`IAudioMeterInformation`, el mismo que mueve las barras del mezclador) de la placa que elijas. No captura ni modifica tu audio: solo mira cuánto nivel pasa.
2. Si no pasa sonido durante el tiempo configurado (por defecto 8 s), asume que el parlante se durmió.
3. Emite por esa misma placa un **tono corto** (frecuencia, duración y nivel configurables) que lo despierta. Como el parlante está apagado en ese momento, normalmente no lo oís.
4. Mientras suena música no hay silencio, así que no emite nada.

Si la salida predeterminada de Windows no es la placa elegida, se pausa sola y retoma cuando vuelve.

## Qué se probó (y qué no)

- Probado **solo** con dos Beoplay S3 conectados por cable a una Focusrite USB, en una única PC con Windows.
- En esa prueba despertó un tono **audible de baja frecuencia** (1 kHz). Tonos cerca de 19 kHz **no** los despertaron, aunque el repo que inspiró esto usa 19 kHz. Puede depender del firmware o del parlante.
- Encontrar un tono realmente inaudible es prueba y error: la ventana tiene controles para ajustar frecuencia, duración y nivel en vivo.
- No hay garantía de que funcione con otros parlantes o placas.

## Uso

1. Abrí `s3-keepawake.exe`.
2. Elegí en **"Placa de los S3"** la salida por la que suenan los parlantes.
3. Con música debe decir **SONANDO** y el pico moverse; en pausa pasa a **en silencio** y cuenta los segundos.
4. Ajustá frecuencia, duración, nivel y tiempo de disparo con las barras (`−` / `+` para ir de a un paso) y probá con **"Probar despertar"**.
5. Cerrar con la **X** la manda a la bandeja del sistema (junto al reloj). Clic en el ícono la muestra de nuevo; botón derecho → **Salir** la cierra del todo.
6. Opcional: casilla **"Iniciar con Windows"**.

La configuración se guarda sola en `%APPDATA%\s3-keepawake\config.txt`. Si algo falla, queda un registro en `%TEMP%\s3-keepawake.log` y, ante un error grave, en `%TEMP%\s3-keepawake-panic.log`.

## Descarga

El ejecutable está en la sección **Releases** del repositorio. **No está firmado digitalmente**, así que Windows SmartScreen puede mostrar un aviso ("Windows protegió tu PC"). Si preferís no confiar en un binario, compilalo vos mismo con el código fuente.

## Compilar

Necesitás [Rust](https://rustup.rs) y, en Windows, las herramientas de compilación de Visual Studio (carga de trabajo "Desktop development with C++").

```powershell
cargo build --release
```

El ejecutable queda en `target\release\s3-keepawake.exe`.

## Créditos

Inspirado en [beoplay-s3-volume-control](https://github.com/d-0-s-t/beoplay-s3-volume-control) (licencia MIT), que documentó que los S3 entran en reposo tras unos 10 s de silencio AUX y que un tono puede despertarlos. Este proyecto no usa su código: en lugar de detectar el reposo por Bluetooth LE, lo infiere del medidor de nivel de Windows.

## Licencia

[MIT](LICENSE).
