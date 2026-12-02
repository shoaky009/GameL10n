"""Pass verification-scoped text extractions to an outer adapter's validator."""
from .gamel10n_host import validation_context


def run_with_validation_context(request, adapter):
    """Call adapter(request, context). Ordinary patch validation receives None."""
    operation = request["operation"]
    context = validation_context(request) if operation == "validate" else None
    response = adapter(request, context)
    response.pop("validationContextVersion", None)
    extraction = response.get("extraction")
    if (operation == "extract" and response.get("success", True)
            and isinstance(extraction, dict) and isinstance(extraction.get("units"), list)):
        response["validationContextVersion"] = 1
    return response
