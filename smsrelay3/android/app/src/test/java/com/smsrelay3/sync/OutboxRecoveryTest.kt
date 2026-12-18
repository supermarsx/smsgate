package com.smsrelay3.sync

import android.content.Context
import androidx.room.Room
import androidx.test.core.app.ApplicationProvider
import com.smsrelay3.data.OutboundMessageStatus
import com.smsrelay3.data.db.AppDatabase
import com.smsrelay3.data.entity.OutboundMessage
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.SQLiteMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], application = android.app.Application::class)
@SQLiteMode(SQLiteMode.Mode.NATIVE)
class OutboxRecoveryTest {
    @Test
    fun reopenedRoomDatabaseRecoversBoundedRowsWithTheirOriginalIdentity() = runBlocking {
        val context = ApplicationProvider.getApplicationContext<Context>()
        val name = "outbox-recovery-${java.util.UUID.randomUUID()}.db"
        val interrupted = fixture("first", 10)
        val later = fixture("second", 20)
        val acked = fixture("already-acked", 0).copy(status = OutboundMessageStatus.ACKED)
        suspend fun withDatabase(block: suspend (AppDatabase) -> Unit) {
            val database = Room.databaseBuilder(context, AppDatabase::class.java, name).build()
            try {
                block(database)
            } finally {
                database.close()
            }
        }

        try {
            withDatabase { database ->
                database.outboundMessageDao().insertAll(listOf(later, acked, interrupted))
            }

            withDatabase { database ->
                val dao = database.outboundMessageDao()
                assertEquals(emptyList<OutboundMessage>(), dao.loadByStatus(OutboundMessageStatus.QUEUED, 10))
                assertEquals(1, dao.requeueInterrupted(OutboundMessageStatus.SENDING, OutboundMessageStatus.QUEUED, 1))
                val recovered = interrupted.copy(status = OutboundMessageStatus.QUEUED)
                assertEquals(listOf(recovered), dao.loadByStatus(OutboundMessageStatus.QUEUED, 10))
                assertEquals(listOf(later), dao.loadByStatus(OutboundMessageStatus.SENDING, 10))
                // Model a local acknowledgement after reusing the original identity.
                dao.update(QueueStateMachine.onSendSuccess(recovered))
            }

            withDatabase { database ->
                val dao = database.outboundMessageDao()
                assertEquals(1, dao.requeueInterrupted(OutboundMessageStatus.SENDING, OutboundMessageStatus.QUEUED, 1))
                assertEquals(0, dao.requeueInterrupted(OutboundMessageStatus.SENDING, OutboundMessageStatus.QUEUED, 1))
                val remaining = later.copy(status = OutboundMessageStatus.QUEUED)
                val recoveredAndAcked = interrupted.copy(status = OutboundMessageStatus.ACKED)
                assertEquals(listOf(remaining), dao.loadByStatus(OutboundMessageStatus.QUEUED, 10))
                assertEquals(listOf(acked, recoveredAndAcked), dao.loadByStatus(OutboundMessageStatus.ACKED, 10))
            }
        } finally {
            context.deleteDatabase(name)
        }
        Unit
    }

    private fun fixture(id: String, createdAt: Long) = OutboundMessage(
        id = id,
        deviceId = "synthetic",
        seq = createdAt,
        createdAtMs = createdAt,
        smsReceivedAtMs = createdAt,
        sender = "fixture",
        content = "synthetic note",
        contentHash = "fixture-${id}",
        simSlotIndex = 0,
        subscriptionId = null,
        iccid = null,
        msisdn = null,
        status = OutboundMessageStatus.SENDING,
        retryCount = 2,
        lastAttemptAtMs = 100,
        source = "fixture"
    )
}
