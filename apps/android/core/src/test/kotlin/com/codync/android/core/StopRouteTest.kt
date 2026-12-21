package com.codync.android.core

import org.junit.Assert.assertEquals
import org.junit.Test

class StopRouteTest {
    @Test fun `stop routes by the surface the user is reading`() {
        assertEquals(StopTarget.None, stopTarget(StopContext.ReadOnly))
        assertEquals(StopTarget.Bot("g"), stopTarget(StopContext.Group("g")))
        assertEquals(StopTarget.Bot("b"), stopTarget(StopContext.Chat("b")))
        assertEquals(StopTarget.Bot("b"), stopTarget(StopContext.Agent("b")))
        assertEquals(StopTarget.Work("b", "t"), stopTarget(StopContext.Work("b", "t")))
    }

    @Test fun `a subagent continuation stops its agent or named task`() {
        assertEquals(StopTarget.Bot("b"), stopTarget(StopContext.Subagent("b")))
        assertEquals(StopTarget.Work("b", "t"), stopTarget(StopContext.Subagent("b", "t")))
    }
}
