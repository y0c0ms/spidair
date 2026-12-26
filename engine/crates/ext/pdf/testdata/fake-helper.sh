#!/bin/sh
# A stand-in for spidair-pdf in the tests (see src/fake_helper.rs). It notes each start and each request beside the name it
# was run as, answers every request with ok, a text and a png, answers one that names bad.pdf with a line that is no reply,
# and never answers one that names hang.pdf.
echo start >> "$0.starts"
while read -r line; do
    printf '%s\n' "$line" >> "$0.requests"
    case "$line" in
        *bad.pdf*) echo nonsense ;;
        *hang.pdf*) ;;
        *)
            id=${line#*\"id\":}
            printf '{"id":%s,"ok":true,"text":"x","png":"aGk="}\n' "${id%%,*}"
            ;;
    esac
done
