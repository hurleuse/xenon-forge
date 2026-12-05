// Structured exception handling in a C title: __except catches an access
// violation of a called function and a status that it raises, and a filter
// that continues the search passes the exception to the outer scope.
#include <xbox360/xboxkrnl.h>

#define STATUS_ACCESS_VIOLATION ((NTSTATUS)0xC0000005L)

static int Failures;

static void Check(int Passed, PCSZ Name)
{
    if (!Passed) {
        Failures++;
    }
    DbgPrint("%s cseh: %s\n", Passed ? "PASS" : "FAIL", Name);
}

__attribute__((noinline)) static void Fault(volatile ULONG *Address)
{
    *Address = 1;
}

static NTSTATUS CatchFault(void)
{
    NTSTATUS Code = 0;

    __try {
        Fault((volatile ULONG *)0);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        Code = GetExceptionCode();
    }
    return Code;
}

static int Inner(void)
{
    __try {
        Fault((volatile ULONG *)0);
    } __except (EXCEPTION_CONTINUE_SEARCH) {
        return 1;
    }
    return 2;
}

static int Outer(void)
{
    __try {
        return Inner();
    } __except (GetExceptionCode() == STATUS_ACCESS_VIOLATION) {
        return 3;
    }
}

int main(int argc, char **argv)
{
    (void)argc;
    (void)argv;

    Check(CatchFault() == STATUS_ACCESS_VIOLATION, "access violation");
    Check(Outer() == 3, "continue search");
    DbgPrint("cseh: %d failed\n", Failures);
    DbgPrint("cseh: done\n");
    return 0;
}
