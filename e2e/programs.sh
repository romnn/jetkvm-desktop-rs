#!/bin/sh
# What every desktop starts: the scene and OS Services.
GSK_RENDERER=cairo GTK_A11Y=none /opt/e2e/scene.py > /opt/e2e/evidence/scene.log 2>&1 &
exec /opt/e2e/squashfs-root/AppRun --serve 127.0.0.1:8080 --terminal > /opt/e2e/evidence/service.log 2>&1
