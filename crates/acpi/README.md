# ACPI tables: the machine's own description, as bytes. Pure - a table in,
# names and numbers out - so it is its own leaf crate, and the machine that
# reads the tables is not the only thing that can be tested. MCFG, FADT, MADT,
# HPET, SPCR and the DSDT `_S5` scan sit under the same rules: a declared
# length is checked against the bytes that arrived, a checksum is a condition
# on use, and a table that says nothing is an honest `None`/empty answer. No
# external dependency.
