from io import BytesIO
from pathlib import Path
from urllib.request import urlopen
from zipfile import ZipFile


REPOSITORY = Path(__file__).resolve().parents[2]
CLIB = REPOSITORY / "src" / "std" / "clib"
ARCHIVE_URL = "https://www.sqlite.org/2021/sqlite-amalgamation-3360000.zip"
REQUIRED_FILES = ("sqlite3.c", "sqlite3.h")


def main():
    missing = [name for name in REQUIRED_FILES if not (CLIB / name).exists()]
    if not missing:
        return

    with urlopen(ARCHIVE_URL, timeout=60) as response:
        archive = ZipFile(BytesIO(response.read()))
        for name in missing:
            source = next(
                (entry for entry in archive.namelist() if entry.endswith("/" + name)),
                None,
            )
            if source is None:
                raise FileNotFoundError(f"{name} was not found in the SQLite amalgamation")
            destination = CLIB / name
            if not destination.exists():
                destination.write_bytes(archive.read(source))


if __name__ == "__main__":
    main()