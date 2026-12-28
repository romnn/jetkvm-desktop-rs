#!/bin/sh
# What every desktop starts: the scene, and OS Services as the check wants it.
# shellcheck disable=SC2086
GSK_RENDERER=cairo GTK_A11Y=none /opt/e2e/scene.py > /opt/e2e/evidence/scene.log 2>&1 &
exec /opt/e2e/squashfs-root/AppRun $OS_SERVICES > /opt/e2e/evidence/service.log 2>&1
