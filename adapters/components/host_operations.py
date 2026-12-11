"""Registered component operations invoked by the application host."""
from importlib import import_module


OPERATIONS = {
    "qlie_patch_copies": ("qlie.qlie_pack_adapter", "host_patch_copies"),
    "qlie_display": ("qlie.qlie_display", "verify"),
    "prepare_siglus_zip": ("siglus.siglus_runtime", "prepare_siglus_zip"),
}


def execute(request):
    operation = OPERATIONS.get(request["handler"])
    if operation is None:
        raise ValueError("unknown component host operation")
    module, function = operation
    return getattr(import_module(f"..{module}", __package__), function)(request)
