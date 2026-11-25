Sample IIS server for tests and the Mac demo (`NOTEPADPRO_IIS_DEMO=<this folder>`).

The `*.xml` files are written in the format of `appcmd list … /xml`, not
captured from a real server; replace them with real output when available:

    appcmd list apppool /config /xml > pools.xml
    appcmd list site /xml > sites.xml
    appcmd list app /xml > apps.xml
    appcmd list vdir /xml > vdirs.xml
    appcmd list wp /xml > wps.xml

`drives/` stands in for the server's disks (`D:\sites\prod\Api` is
`drives/D/sites/prod/Api`) so the demo can open site folders and files.
