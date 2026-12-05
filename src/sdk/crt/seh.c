/*
 * Language handler of C structured exception handling (__try): calls the
 * exception filters while an exception is dispatched and the termination
 * handlers while frames are unwound.
 */

#include <xbox360/xboxkrnl.h>

/* Calls the filter or termination handler at Handler (seh.S). */
LONG __C_ExecuteExceptionFilter(PEXCEPTION_POINTERS ExceptionPointers, ULONG_PTR Handler, ULONG_PTR EstablisherFrame);
VOID __C_ExecuteTerminationHandler(BOOLEAN AbnormalTermination, ULONG_PTR Handler, ULONG_PTR EstablisherFrame);

EXCEPTION_DISPOSITION __C_specific_handler(
    PEXCEPTION_RECORD ExceptionRecord,
    ULONG_PTR EstablisherFrame,
    PCONTEXT ContextRecord,
    PDISPATCHER_CONTEXT DispatcherContext)
{
    ULONG_PTR ControlPc = DispatcherContext->ControlPc;
    /* The handler data is the word 4 bytes before the function. */
    PSCOPE_TABLE ScopeTable = ((PSCOPE_TABLE *)(ULONG_PTR)DispatcherContext->FunctionEntry->BeginAddress)[-1];

    if ((ExceptionRecord->ExceptionFlags & EXCEPTION_UNWIND) == 0) {
        EXCEPTION_POINTERS ExceptionPointers = {ExceptionRecord, ContextRecord};

        for (ULONG Index = 0; Index < ScopeTable->Count; Index++) {
            if (ControlPc < ScopeTable->ScopeRecord[Index].BeginAddress
                || ControlPc >= ScopeTable->ScopeRecord[Index].EndAddress
                || ScopeTable->ScopeRecord[Index].JumpTarget == 0) {
                continue;
            }

            LONG Value = __C_ExecuteExceptionFilter(
                &ExceptionPointers, ScopeTable->ScopeRecord[Index].HandlerAddress, EstablisherFrame);
            if (Value < 0) {
                return ExceptionContinueExecution;
            }
            if (Value > 0) {
                RtlUnwind2(
                    (PVOID)EstablisherFrame,
                    (PVOID)(ULONG_PTR)ScopeTable->ScopeRecord[Index].JumpTarget,
                    ExceptionRecord,
                    (PVOID)(ULONG_PTR)ExceptionRecord->ExceptionCode,
                    ContextRecord);
            }
        }
    } else {
        /* Run the termination handlers of the scopes that the unwind leaves. */
        ULONG_PTR TargetPc = ContextRecord->Iar;

        for (ULONG Index = 0; Index < ScopeTable->Count; Index++) {
            if (ControlPc < ScopeTable->ScopeRecord[Index].BeginAddress
                || ControlPc >= ScopeTable->ScopeRecord[Index].EndAddress) {
                continue;
            }
            if (TargetPc >= ScopeTable->ScopeRecord[Index].BeginAddress
                && TargetPc <= ScopeTable->ScopeRecord[Index].EndAddress) {
                break;
            }

            if (ScopeTable->ScopeRecord[Index].JumpTarget != 0) {
                if (TargetPc == ScopeTable->ScopeRecord[Index].JumpTarget) {
                    break;
                }
            } else {
                DispatcherContext->ControlPc = ScopeTable->ScopeRecord[Index].EndAddress + 4;
                __C_ExecuteTerminationHandler(TRUE, ScopeTable->ScopeRecord[Index].HandlerAddress, EstablisherFrame);
            }
        }
    }

    return ExceptionContinueSearch;
}
