#!/usr/bin/env bash
# Turns the output of `cargo kani --output-format terse` (on standard input)
# into a Markdown table of the proofs and how each ended, for the summary
# of a CI run. Kani's SARIF report only lists failures, so a run where
# every proof holds would otherwise show nothing.
set -euo pipefail

awk '
    /^Checking harness / {
        name = $3
        sub(/\.\.\.$/, "", name)
        sub(/^proofs::/, "", name)
        next
    }
    /^VERIFICATION:- / { result = $2; next }
    /^Verification Time: / && name != "" {
        rows = rows sprintf("| `%s` | %s | %.1f s |\n", name,
            result == "SUCCESSFUL" ? "holds" : "**" tolower(result) "**", $3 + 0)
        name = ""
        next
    }
    /^Complete - / { totals = totals "\n" $0 }
    END {
        print "## Kani proofs"
        print ""
        if (rows == "") {
            print "No proof was checked: Kani did not get that far. See the log."
            exit
        }
        print "| Proof | Result | Time |"
        print "|---|---|---|"
        printf "%s", rows
        print totals
    }
'
