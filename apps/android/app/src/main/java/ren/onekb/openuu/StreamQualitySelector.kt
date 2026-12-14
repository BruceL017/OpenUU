package ren.onekb.openuu

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/** Share the same order and readable labels across settings, live controls and hosting. */
@Composable
internal fun StreamQualitySelector(
    current: StreamQualityPreset,
    onSelect: (StreamQualityPreset) -> Unit,
    background: Color,
    selection: Color,
    border: Color,
    primary: Color,
    secondary: Color
) {
    BoxWithConstraints(
        Modifier.fillMaxWidth().clip(RoundedCornerShape(8.dp)).background(background).padding(2.dp)
    ) {
        val presets = StreamQualityPreset.entries
        val cellWidth = 88.dp * LocalDensity.current.fontScale
        val columns = when {
            maxWidth >= cellWidth * presets.size -> presets.size
            maxWidth >= cellWidth * 3 -> 3
            else -> 2
        }
        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
            presets.chunked(columns).forEach { group ->
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(2.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    group.forEach { preset ->
                        val active = preset == current
                        Surface(
                            onClick = { onSelect(preset) },
                            color = if (active) selection else Color.Transparent,
                            shape = RoundedCornerShape(6.dp),
                            border = if (active) BorderStroke(0.5.dp, border) else null,
                            modifier = Modifier.weight(1f).semantics { selected = active }
                        ) {
                            Box(Modifier.padding(6.dp), contentAlignment = Alignment.Center) {
                                Text(
                                    text = preset.shortLabel,
                                    fontSize = 12.sp,
                                    fontWeight = if (active) FontWeight.SemiBold else FontWeight.Normal,
                                    color = if (active) primary else secondary,
                                    textAlign = TextAlign.Center
                                )
                            }
                        }
                    }
                }
            }
        }
    }
}
