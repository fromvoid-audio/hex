# Build hex from source

Building turns the files on GitHub into a program you can run. Choose **one** guide for your computer.

| Computer | What to expect |
| --- | --- |
| [macOS](#macos) | Start here if your Mac has an Apple chip. This is the primary platform for the alpha. |
| [Linux](#linux) | Experimental instructions for Ubuntu 24.04 LTS Desktop, 64-bit Intel or AMD. |
| [Windows](#windows) | Experimental instructions for Windows 11, 64-bit Intel or AMD. |

The Linux and Windows steps have not been tested end to end. Compilation, opening a window and playing audio may still fail on those platforms.

**Before you start**, connect to the internet and make sure you can open the [hex repository](https://github.com/fromvoid-audio/hex). You may need permission to install software. Git downloads the source files. Rustup installs Rust and its build tool, Cargo. Cargo downloads the code libraries hex needs automatically. The build creates a program in the `target/release` folder inside your copy of hex.

Copy one line at a time into the indicated window, press **Enter** and wait for the prompt to return. Stop if a command reports an error. The first build can take a while. Lines starting with `Downloading` or `Compiling` are normal.

## macOS

### 1. Check your Mac and install Apple's tools

Open **Apple menu → About This Mac**. Look for **Chip** followed by Apple M1, M2 or another M-series chip. Intel Macs are outside this guide.

Press **Command + Space**, type **Terminal**, then press **Return**. Run the following command and click **Install** when prompted. [Apple's Command Line Tools](https://developer.apple.com/documentation/xcode/installing-the-command-line-tools/) include Git and the native compiler. If they're already installed, continue.

```sh
xcode-select --install
```

Wait for installation to finish. Both commands below should print version information.

```sh
git --version
clang --version
```

### 2. Install Rust

Run the [official Rustup installer](https://rustup.rs/) and press **Return** to accept the default installation. The second line makes Cargo available in this Terminal window.

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"
```

### 3. Download and build hex

```sh
cd "$HOME"
git clone https://github.com/fromvoid-audio/hex.git
cd hex
rustc --version
cargo build --release --locked -p hex-desktop
```

Rustup reads [the project's Rust version](../rust-toolchain.toml) inside the hex folder. Expect `rustc 1.94.0` for this checkout. When Cargo prints `Finished`, start hex.

```sh
./target/release/hex-desktop
```

This runs directly from Terminal. It leaves your Applications folder unchanged. Quit hex before using that window again. To explore the demo, run `./target/release/hex-desktop --demo`.

## Linux

### 1. Install the Ubuntu packages

On Ubuntu Desktop, press **Ctrl + Alt + T** to open Terminal. These commands install Git, the download and compilation tools, audio and font libraries, X11 window and keyboard support, and the Vulkan graphics loader. Enter your login password if asked. It stays invisible as you type. Review the package list and press **Y** to proceed.

```sh
sudo apt update
sudo apt install git curl ca-certificates build-essential pkg-config libasound2-dev libfontconfig1-dev libfreetype6-dev libxcb1-dev libxcb-xkb-dev libxkbcommon-dev libxkbcommon-x11-dev libvulkan1
```

Use a desktop session with a working Vulkan graphics driver and X11 or XWayland. Run `echo "$DISPLAY"`. If the result is blank, sign in to a graphical session with X11 support before trying to open hex.

### 2. Install Rust

Run the [Rustup installer](https://rustup.rs/), accept the default installation, then run the second line.

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"
```

### 3. Download, build and run hex

Keep `--features gpui/x11` in the build command. It enables the Linux window system that hex's default build leaves off.

```sh
cd "$HOME"
git clone https://github.com/fromvoid-audio/hex.git
cd hex
rustc --version
cargo build --release --locked -p hex-desktop --features gpui/x11
```

When Cargo prints `Finished`, try opening the program.

```sh
./target/release/hex-desktop
```

If the build reports a missing library, run the following check. Each library should print a version. If one is missing, check the package installation in step 1 for errors.

```sh
pkg-config --modversion alsa fontconfig freetype2 xcb xcb-xkb xkbcommon xkbcommon-x11
```

## Windows

### 1. Install these three tools in order

1. Download [Git for Windows](https://git-scm.com/install/windows) for **x64**. Run the installer and keep the defaults, including Git access from the command line.
2. On [Microsoft's downloads page](https://visualstudio.microsoft.com/downloads/), find **Build Tools for Visual Studio** under **Tools for Visual Studio**. Run the installer, select **Desktop development with C++** and check the installation details for **MSVC x64/x86 build tools** and a **Windows 11 SDK**. The SDK includes the shader compiler used to build the graphics interface. Click **Install** and restart if prompted.
3. Download the **64-bit** Windows installer from [Rustup](https://rustup.rs/). Run `rustup-init.exe` and press **Enter** for the default installation.

### 2. Check the tools

Open **Start**, search for **x64 Native Tools Command Prompt for VS** and open [that shortcut](https://learn.microsoft.com/en-us/cpp/build/building-on-the-command-line). Use this window for all the Windows commands below.

```bat
git --version
cargo --version
where cl.exe
where fxc.exe
```

The first two commands should show versions and the last two should show file paths. If a file is missing, open **Visual Studio Installer → Modify** and check the C++ tools for `cl.exe` or the Windows SDK for `fxc.exe`. Reopen the x64 prompt after installation.

### 3. Download, build and run hex

The standard build uses Windows audio (WASAPI). For [ASIO](#windows-asio), follow the commands through `rustc --version`, then use the optional build below.

```bat
cd /d "%USERPROFILE%"
git clone https://github.com/fromvoid-audio/hex.git
cd hex
rustc --version
cargo build --release --locked -p hex-desktop
```

When Cargo prints `Finished`, try opening the program.

```bat
.\target\release\hex-desktop.exe
```

### Windows ASIO

ASIO support is experimental. You need the **SDK to compile hex** and your **interface manufacturer's 64-bit Windows ASIO driver to use it**. Install that driver, connect the interface and check that its control panel opens. If you already have an ASIO-enabled executable, skip to **Select the interface**.

**Build with ASIO**

1. Complete Windows steps 1 and 2 above and clone hex as in step 3. Install [LLVM for Windows x64](https://github.com/llvm/llvm-project/releases) using the `LLVM-…-win64.exe` installer. The build uses [libclang](https://rust-lang.github.io/rust-bindgen/requirements.html) to read the SDK headers.
2. In the x64 Native Tools Command Prompt, download the [ASIO SDK](https://github.com/audiosdk/asio) once, outside the hex checkout. Review its [license](https://github.com/audiosdk/asio/blob/496a0765b8bb9c26f764f22f9a9712a937177db2/LICENSE.txt) before distributing a build.

```bat
git clone https://github.com/audiosdk/asio.git "%USERPROFILE%\asio-sdk"
git -C "%USERPROFILE%\asio-sdk" checkout 496a0765b8bb9c26f764f22f9a9712a937177db2
```

3. Run this block each time you build in a new prompt. Adjust the paths if you installed LLVM or the SDK elsewhere. Both `dir` commands should find a file before you run Cargo.

```bat
cd /d "%USERPROFILE%\hex"
set "LIBCLANG_PATH=C:\Program Files\LLVM\bin"
set "CPAL_ASIO_DIR=%USERPROFILE%\asio-sdk"
dir "%LIBCLANG_PATH%\libclang.dll"
dir "%CPAL_ASIO_DIR%\common\asio.h"
cargo build --release --locked -p hex-desktop --features asio
```

When Cargo prints `Finished`, run `.\target\release\hex-desktop.exe`. A standard build writes to the same location, so keep using `--features asio` for updates.

**Select the interface**

1. Set the interface sample rate to match the project in the driver's control panel. Start with the driver's default buffer size.
2. In hex settings, find **audio output**, click **refresh**, choose **asio ·** followed by your driver name and click **apply audio output**. Play a project to check the output.
3. For recording, select the same **asio ·** driver in the audio input menu. Arm an arrangement track, record a short take against a click and check its placement on playback. For WASAPI use Windows audio for both input and output. Mixing ASIO and WASAPI prevents automatic placement because the two backends use different clocks.

Only one ASIO driver can be active at a time. To switch, stop recording, select **follow system default**, apply it and refresh the list. This also returns playback to WASAPI. If the driver is missing, close other audio apps, check the manufacturer’s driver installation and confirm you launched the ASIO build.

## Run hex again

Open the same kind of terminal you used above. Go back to the hex folder and run the program. You only need to build again when the source changes.

| System | Go to the folder | Start hex |
| --- | --- | --- |
| macOS or Linux | `cd "$HOME/hex"` | `./target/release/hex-desktop` |
| Windows | `cd /d "%USERPROFILE%\hex"` | `.\target\release\hex-desktop.exe` |

## If you get stuck

- **Git asks you to sign in or says “repository not found”.** Sign in to GitHub with an account that can open the repository. If you have access in the browser, you can also choose **Code → Download ZIP**, extract the archive, and open a terminal in the extracted folder containing `Cargo.toml`. Resume at `rustc --version`. Use that folder for future launches.
- **“Destination path 'hex' already exists”.** If you already downloaded hex, skip the clone command and enter that folder. If it contains something else, leave it alone and choose another location.
- **“cargo” or “rustc” is missing.** Reopen your terminal after installing Rustup and return to the hex folder.
- **“Could not find Cargo.toml”.** Check the current folder with `ls` on macOS or Linux, or `dir` on Windows. You should see both `Cargo.toml` and `rust-toolchain.toml`.
- **The build stops with an error.** If you ask for help, include your operating system, the output of `rustc --version`, the build command and the first error message. Remove personal paths and any credentials before sharing.
