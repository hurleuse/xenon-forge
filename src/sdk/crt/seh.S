/*
 * Calls the exception filter or termination handler in r4 with the
 * establisher frame in r5 and r12. The handler returns to the caller.
 */

	.text
	.globl __C_ExecuteExceptionFilter
	.globl __C_ExecuteTerminationHandler
	.type __C_ExecuteExceptionFilter, @function
	.balign 4
__C_ExecuteExceptionFilter:
__C_ExecuteTerminationHandler:
	mtctr 4
	mr 12, 5
	bctr
	.size __C_ExecuteExceptionFilter, .-__C_ExecuteExceptionFilter
