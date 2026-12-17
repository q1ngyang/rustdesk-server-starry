#!/usr/bin/python3
"""Debian postinst state preparation; embedded in root-owned package metadata.

No recursive pathname chown/chmod and no service-controlled Python imports.
Linux /proc and Python3 are required. No alternate roots are accepted by CLI.
"""
import contextlib
import grp
import os
import pwd
import stat
import sys


class BoundaryError(Exception):
    pass


class StatePaths:
    def __init__(self, uid, gid, trusted_uid=0):
        self.uid, self.gid, self.trusted_uid = uid, gid, trusted_uid
        self.stack = contextlib.ExitStack()
        self.edges = []

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.stack.close()

    def keep(self, fd):
        self.stack.callback(os.close, fd)
        return fd

    @staticmethod
    def identity(st):
        return st.st_dev, st.st_ino

    def remember(self, parent, name, fd):
        edge = (parent, name, fd)
        self.edges.append(edge)
        self.check_edge(edge)

    def check_edge(self, edge):
        parent, name, fd = edge
        st = os.stat(name, dir_fd=parent, follow_symlinks=False)
        if self.identity(st) != self.identity(os.fstat(fd)):
            raise BoundaryError('path_replaced')

    def unchanged(self):
        for edge in self.edges:
            self.check_edge(edge)

    def trusted(self, path):
        # Every ancestor is checked, not merely the final component. The CLI
        # only supplies /etc and /var/lib. Tests pass their own private roots.
        if not os.path.isabs(path) or '..' in path.split('/'):
            raise BoundaryError('invalid_anchor')
        fd = self.keep(os.open('/', os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC))
        for name in path.split('/')[1:]:
            if not name:
                continue
            parent = fd
            fd = self.keep(os.open(name, os.O_RDONLY | os.O_DIRECTORY |
                                   os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent))
            st = os.fstat(fd)
            # Fixture ancestors may be root-owned; no writable shared ancestor.
            if st.st_uid not in {0, self.trusted_uid} or st.st_mode & 0o022:
                raise BoundaryError('untrusted_anchor')
            self.remember(parent, name, fd)
        return fd

    def directory(self, parent, name, owner, mode, root_only=False,
                  preserve_existing=False, group=None):
        created = False
        try:
            os.mkdir(name, 0o700, dir_fd=parent)
            created = True
        except FileExistsError:
            pass
        fd = self.keep(os.open(name, os.O_RDONLY | os.O_DIRECTORY |
                               os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent))
        st = os.fstat(fd)
        allowed = {self.trusted_uid} if root_only else {self.trusted_uid, self.uid}
        if st.st_uid not in allowed or st.st_nlink == 0:
            raise BoundaryError('directory_owner')
        if root_only and st.st_mode & 0o022:
            raise BoundaryError('untrusted_directory')
        self.remember(parent, name, fd)
        if created or not preserve_existing:
            if group is None:
                group = self.gid if owner == self.uid else self.trusted_uid
            os.fchown(fd, owner, group)
            os.fchmod(fd, mode)
        return fd

    def regular(self, parent, name, optional=False):
        try:
            pin = self.keep(os.open(name, os.O_PATH | os.O_NOFOLLOW |
                                    os.O_CLOEXEC, dir_fd=parent))
        except FileNotFoundError:
            if optional:
                return None
            raise
        self.validate_file(pin)
        self.remember(parent, name, pin)
        # O_PATH first rejects FIFOs/devices/sockets without opening their I/O
        # endpoint. /proc/self/fd refers to this already pinned inode, not a
        # second lookup of the service-replaceable name.
        fd = self.keep(os.open('/proc/self/fd/' + str(pin),
                               os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC))
        if self.identity(os.fstat(pin)) != self.identity(os.fstat(fd)):
            raise BoundaryError('descriptor_changed')
        self.validate_file(fd)
        return fd

    def validate_file(self, fd):
        st = os.fstat(fd)
        if not stat.S_ISREG(st.st_mode):
            raise BoundaryError('not_regular')
        if st.st_nlink != 1:
            raise BoundaryError('hardlink_or_unlinked')
        if st.st_uid not in {self.trusted_uid, self.uid}:
            raise BoundaryError('file_owner')
        return st

    def metadata(self, fd, owner, group, mode):
        self.unchanged()
        self.validate_file(fd)
        os.fchown(fd, owner, group)
        os.fchmod(fd, mode)

    def token(self, etc):
        # Maintenance deployments retain the original shared token location.
        name = 'local-control.token'
        fd = self.regular(etc, name, optional=True)
        if fd is None:
            contents = os.urandom(32).hex().encode('ascii')
            self.unchanged()
            # Exclusive create never truncates a competing file or follows a
            # link. If another writer wins, fail this maintenance invocation.
            fd = self.keep(os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL |
                                   os.O_NOFOLLOW | os.O_CLOEXEC, 0o600, dir_fd=etc))
            self.remember(etc, name, fd)
            self.metadata(fd, self.uid, self.gid, 0o600)
            view = memoryview(contents)
            while view:
                view = view[os.write(fd, view):]
            os.fsync(fd)
            os.fsync(etc)
        else:
            self.metadata(fd, self.uid, self.gid, 0o600)

    def prepare(self, component, etc_parent, state_parent):
        state = self.directory(state_parent, 'rustdesk-server-starry', self.uid, 0o750)
        # service-intent.sh only operates below this root-only anchor; never
        # repair an already service-writable intent root into a trusted one.
        self.directory(state_parent, 'rustdesk-server-starry-package-state',
                       self.trusted_uid, 0o700, root_only=True)
        if component != 'hbbr':
            etc = self.directory(etc_parent, 'rustdesk-server-starry',
                                 self.trusted_uid, 0o750, root_only=True,
                                 preserve_existing=True, group=self.gid)
            managed = self.directory(etc, 'managed', self.trusted_uid, 0o770)
            os.fchown(managed, self.trusted_uid, self.gid)
            config = self.regular(managed, 'config.yaml', optional=True)
            if config is not None:
                mode = 0o600 | (os.fstat(config).st_mode & 0o040)
                self.metadata(config, self.uid, self.gid, mode)
            self.token(etc)
            if component == 'agent':
                self.directory(state, 'config-history', self.uid, 0o700)
                config = self.regular(etc, 'control-agent.yaml')
                self.metadata(config, self.trusted_uid, self.gid, 0o640)
        self.unchanged()


def main():
    if os.geteuid() != 0 or len(sys.argv) != 2 or sys.argv[1] not in {'hbbs', 'hbbr', 'agent'}:
        print('starry-state: invalid_invocation', file=sys.stderr)
        return 64
    try:
        user = pwd.getpwnam('rustdesk-starry')
        group = grp.getgrnam('rustdesk-starry')
        with StatePaths(user.pw_uid, group.gr_gid) as paths:
            paths.prepare(sys.argv[1], paths.trusted('/etc'), paths.trusted('/var/lib'))
    except BoundaryError as error:
        print('starry-state: ' + str(error), file=sys.stderr)
        return 1
    except (OSError, KeyError):
        # No payload, raw path/error chain, or credentials in package logs.
        print('starry-state: filesystem_or_identity_error', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
