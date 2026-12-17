"""Run against a built rustdesk-utils binary in an isolated directory."""
import hashlib
import os
import subprocess as sp
import sys
import tempfile
from pathlib import Path


def main():
    utils = Path(sys.argv[1]).resolve()
    original = Path.cwd()
    try:
        verify(utils)
    finally:
        os.chdir(original)


def verify(utils):
    with tempfile.TemporaryDirectory() as base:
        os.chdir(base)
        cmd = [utils, 'init-identity']
        writers = [sp.Popen(cmd, stdout=sp.PIPE) for _ in range(8)]
        out = [p.communicate()[0].strip() for p in writers]
        assert len(set(out)) == 1 and all((p.returncode == 0 for p in writers))
        pk = Path('id_ed25519.pub')
        sk = Path('id_ed25519')
        assert pk.read_bytes() == out[0] and all(
            f.stat().st_mode & 0o777 == 0o600 for f in (pk, sk)
        )
        print('8 concurrent writers, public fingerprint', hashlib.sha256(out[0]).hexdigest())

        def reject():
            before = {p: p.read_bytes() for p in Path('.').iterdir()}
            res = sp.run(cmd, capture_output=True)
            assert res.returncode == 1 and (not res.stdout) and (b'Restore' in res.stderr)
            assert before == {p: p.read_bytes() for p in Path('.').iterdir()}

        pk.rename('saved')
        reject()
        pk.write_bytes(b'inconsistent')
        reject()
        Path('saved').replace(pk)
        sk.rename('saved')
        reject()
        pk.rename('pub')
        Path('db_v2.sqlite3').touch()
        reject()
        Path('saved').rename(sk)
        Path('pub').rename(pk)
        assert sp.check_output(cmd).strip() == out[0]
        print('incomplete, inconsistent, existing DB and matched restore OK')


if __name__ == "__main__":
    main()
