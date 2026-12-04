"""Windows generic credentials, UTF-8 blob compatible with the Rust backend."""
import ctypes as c
from ctypes import wintypes as w


class Credential(c.Structure):
    _fields_ = [
        ("Flags", w.DWORD), ("Type", w.DWORD), ("TargetName", w.LPWSTR),
        ("Comment", w.LPWSTR), ("LastWritten", w.FILETIME),
        ("CredentialBlobSize", w.DWORD), ("CredentialBlob", c.c_void_p),
        ("Persist", w.DWORD), ("AttributeCount", w.DWORD), ("Attributes", c.c_void_p),
        ("TargetAlias", w.LPWSTR), ("UserName", w.LPWSTR),
    ]


api = c.WinDLL("advapi32", use_last_error=True)
ptr = c.POINTER(Credential)
api.CredReadW.argtypes = [w.LPCWSTR, w.DWORD, w.DWORD, c.POINTER(ptr)]
api.CredWriteW.argtypes = [ptr, w.DWORD]
api.CredDeleteW.argtypes = [w.LPCWSTR, w.DWORD, w.DWORD]
api.CredFree.argtypes = [c.c_void_p]


def target(client, field):
    if client not in ("antigravity",) or field not in ("pair", "endpoint"):
        raise ValueError("Invalid connector")
    return f"GeminiWebBridge/RuntimeApiKey/gemini-{client}-{field}"


def read(client, field):
    entry = ptr()
    if not api.CredReadW(target(client, field), 1, 0, c.byref(entry)):
        if c.get_last_error() == 1168:
            return None
        raise c.WinError(c.get_last_error())
    try:
        data = entry.contents
        return c.string_at(data.CredentialBlob, data.CredentialBlobSize).decode()
    finally:
        api.CredFree(entry)


def pair(client, nonce):
    blob = c.create_string_buffer(nonce.encode())
    entry = Credential(Type=1, TargetName=target(client, "pair"), Persist=2,
                       CredentialBlobSize=len(blob.value), CredentialBlob=c.addressof(blob))
    if not api.CredWriteW(c.byref(entry), 0):
        raise c.WinError(c.get_last_error())


def remove(client, field):
    if not api.CredDeleteW(target(client, field), 1, 0) and c.get_last_error() != 1168:
        raise c.WinError(c.get_last_error())
