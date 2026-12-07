#!/bin/sh
# Git clean filter for the message catalogues: drops the line numbers from
# the `#:` reference lines, keeps the file names, joins the lines of one
# entry into one line and removes repeated file names. The working copy
# keeps its numbers; only the stored blob is changed.
exec awk '
function flush(    i, out) {
    if (n == 0) return
    out = "#:"
    delete seen
    for (i = 1; i <= n; i++) {
        if (!(refs[i] in seen)) {
            seen[refs[i]] = 1
            out = out " " refs[i]
        }
    }
    print out
    n = 0
}
/^#: / {
    k = split(substr($0, 4), a, " ")
    for (j = 1; j <= k; j++) {
        f = a[j]
        sub(/:[0-9]+$/, "", f)
        refs[++n] = f
    }
    next
}
{ flush(); print }
END { flush() }
'
