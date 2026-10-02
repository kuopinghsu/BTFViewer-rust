"""Permissive PySide6 stub so V1's headless CLI imports without Qt installed."""
import sys, types, importlib.abc, importlib.machinery

class _Meta(type):
    def __getattr__(cls, name):
        if name.startswith("__"):
            raise AttributeError(name)
        return _Stub
    def __or__(cls, o): return cls
    __ror__ = __and__ = __rand__ = __add__ = __radd__ = __or__
    def __iter__(cls): return iter(())
    def __int__(cls): return 0
    def __index__(cls): return 0

class _Stub(metaclass=_Meta):
    def __init__(self, *a, **k): pass
    def __call__(self, *a, **k): return _Stub()
    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        return _Stub()
    def __or__(self, o): return self
    __ror__ = __and__ = __rand__ = __add__ = __radd__ = __or__
    def __bool__(self): return False
    def __iter__(self): return iter(())
    def __int__(self): return 0
    def __index__(self): return 0
    def __set_name__(self, owner, name): pass
    def connect(self, *a, **k): pass
    def emit(self, *a, **k): pass

class _Mod(types.ModuleType):
    def __getattr__(self, name):
        if name.startswith("__"):
            raise AttributeError(name)
        return _Stub

class _Finder(importlib.abc.MetaPathFinder, importlib.abc.Loader):
    def find_spec(self, fullname, path, target=None):
        if fullname == "PySide6" or fullname.startswith("PySide6.") or fullname == "shiboken6":
            return importlib.machinery.ModuleSpec(fullname, self, is_package=True)
        return None
    def create_module(self, spec):
        m = _Mod(spec.name); m.__path__ = []; return m
    def exec_module(self, module): pass

sys.meta_path.insert(0, _Finder())
