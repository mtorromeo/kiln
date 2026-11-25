#!/bin/sh
# Runs Kiln in MainUI's place. runtime.sh starts MainUI from miyoo/app with
# its own LD_LIBRARY_PATH, so this script sets the environment that Kiln has
# when it runs as an app.
sysdir=/mnt/SDCARD/.tmp_update
appdir=/mnt/SDCARD/App/Kiln

cd "$appdir" || exit 0
export PATH="$sysdir/bin:$PATH"
export LD_LIBRARY_PATH="/lib:/config/lib:/mnt/SDCARD/miyoo/lib:$sysdir/lib:$sysdir/lib/parasyte"
# Onion has no CA store: the downloads read the bundle shipped with the app.
export SSL_CERT_FILE="$appdir/cacert.pem"
# Tells Kiln that it is the main interface.
export KILN_HOME=1

if [ ! -f ./kiln ]; then
    sh home/disable.sh --session
    exit 0
fi

# runtime.sh changes the resolution only for apps and games with a
# full_resolution file. batmon and keymon read the new size on SIGUSR1.
set_resolution() {
    fbset -g "$1" "$2" "$1" "$(($2 * 2))" 32
    killall -SIGUSR1 batmon keymon 2> /dev/null
}

if [ -f /tmp/new_res_available ]; then
    set_resolution 752 560
fi

# runtime.sh starts Kiln again after every game and app. The log of the run
# before is kept, in case it crashed.
mv -f kiln.log kiln.log.old 2> /dev/null
./kiln 2> kiln.log
status=$?

if [ -f /tmp/new_res_available ]; then
    set_resolution 640 480
fi

# Kiln exits with 0 when it starts a game or an app, or opens the Game
# Switcher. Any other status is a crash: MainUI takes over until the next
# boot, so that a Kiln that fails at start does not loop. keymon kills Kiln
# when the console turns off, and that is not a crash.
if [ $status -ne 0 ] && [ ! -f /tmp/.offOrder ] && [ ! -f /tmp/shutting_down ]; then
    echo "Kiln exited with status $status, MainUI takes over" >> kiln.log
    sh home/disable.sh --session
fi
exit 0
