#!/bin/sh
# Sets up the git filter that keeps line numbers out of the message
# catalogues (app/po/*.po). Run it once in each clone: the filter's
# command is local git configuration, which git does not version.
set -e
top=$(git rev-parse --show-toplevel)
cd "$top"
git config filter.po-nolines.clean "sh app/tools/po-strip-lines.sh"
echo "filter.po-nolines configured in $top/.git/config"
